// SPDX-License-Identifier: GPL-3.0-only
//! 设置面板自绘（Achromatic Crystal 风格）：tiny-skia 绘制素面双区画布与液态玻璃控件，
//! DirectWrite 按角色（展示无衬线标题 / 无衬线正文 / 等宽技术读数）栅格化文字。

use tiny_skia::{Pixmap, Transform};

use crate::editor::Point;
use crate::overlay::geometry::SelRect;
use crate::render::glass::{GlassStyle, LensStyle, render_glass_lens, render_glass_surface, render_studio_backdrop};
use crate::render::text::{self as dwrite, FontSpec};

use super::Panel;
use super::controls::{
    CONTENT_HEADER_H, Item, LABEL_FONT, Layout, NAV_H, NAV_TOP_PAD, NAV_W, PAD, Row, RowId, RowKind, Section,
};

/// 绘制整个面板：纯净建筑画布 → 克制素面左侧导航栏 + 1px 发丝隔线 → 液态玻璃交互控件。
/// 严格贯彻「控件用液态玻璃、面板用纯净素面」（Glass on the controls, plain panels），彻底消除脏灰阴影块。
pub(super) fn render(pixmap: &mut Pixmap, panel: &Panel, layout: &Layout) {
    let p = panel.palette;
    let s = panel.scale;
    let dark = p.bg[0] < 128;

    // 1) 纯净无色建筑画布（零泥斑、零渐变光团，让所有玻璃控件成为主角）
    render_studio_backdrop(pixmap, dark);

    // 2) 极简克制素面左侧导轨 + 1px 极细发丝分隔线（无脏灰投影、无重盒感）
    let nw = (NAV_W as f32 * s).round().max(48.0);
    if let Some(rail) = tiny_skia::Rect::from_xywh(0.0, 0.0, nw, layout.height as f32) {
        let mut paint = tiny_skia::Paint::default();
        let rc = if dark { [21, 21, 23, 255] } else { [241, 241, 244, 255] };
        paint.set_color_rgba8(rc[0], rc[1], rc[2], rc[3]);
        pixmap.fill_rect(rail, &paint, Transform::identity(), None);
    }
    if let Some(line) = tiny_skia::Rect::from_xywh(nw - 1.0, 0.0, 1.0, layout.height as f32) {
        let mut paint = tiny_skia::Paint::default();
        let lc = if dark { [255, 255, 255, 18] } else { [0, 0, 0, 16] };
        paint.set_color_rgba8(lc[0], lc[1], lc[2], lc[3]);
        pixmap.fill_rect(line, &paint, Transform::identity(), None);
    }

    // 3) 「模型」页顶部子页签液态玻璃外槽：先于各 Tab 活动透镜绘制
    if let Some(bar) = layout.tab_bar {
        if dark {
            render_glass_surface(pixmap, bar, bar.h as f32 * 0.48, true, s, GlassStyle::Dock);
        } else {
            render_glass_lens(
                pixmap,
                bar,
                bar.h as f32 * 0.48,
                false,
                s,
                LensStyle::Field { focused: false },
            );
        }
    }

    let mut nav_idx = 0usize;
    let mut row_idx = 0usize;
    for item in &layout.items {
        match item {
            Item::Nav(sec) => {
                draw_nav_item(pixmap, panel, *sec, nav_idx);
                nav_idx += 1;
            }
            Item::Tab(tab) => draw_tab(pixmap, panel, tab),
            Item::Row(row) => {
                draw_row(pixmap, panel, row, row_idx);
                row_idx += 1;
            }
        }
    }
    draw_content_header(pixmap, panel);
    super::savepage::draw_help(pixmap, panel);
    super::savepage::draw_list(pixmap, panel, layout);
    super::toolbar_page::draw_hint(pixmap, panel, layout);

    super::nav_icons::draw_sidebar_colophon(pixmap, p, s, layout.height);
    super::copyinfo::draw_toast(pixmap, panel, layout.height);
}

/// 左侧悬浮导航坞内的导航项：选中项抬升为饱满圆角液态玻璃透镜，彻底去掉土气左侧竖条。
fn draw_nav_item(pixmap: &mut Pixmap, panel: &Panel, sec: Section, idx: usize) {
    let p = panel.palette;
    let s = panel.scale;
    let dark = p.bg[0] < 128;
    let h = (NAV_H as f32 * s) as i32;
    let nw = (NAV_W as f32 * s) as i32;
    let top = (NAV_TOP_PAD as f32 * s) as i32;
    let y0 = top + idx as i32 * h;
    let mx = (16.0 * s).round() as i32;
    let my = (3.0 * s).round() as i32;
    let pill = SelRect {
        x: mx,
        y: y0 + my,
        w: (nw - mx * 2).max(32),
        h: (h - my * 2).max(16),
    };
    let rad = (pill.h as f32 * 0.45).min(12.0 * s);
    let selected = panel.section == sec;
    let hovered = panel.nav_hover == Some(sec);
    if selected {
        render_glass_lens(pixmap, pill, rad, dark, s, LensStyle::Active);
    } else if hovered {
        render_glass_lens(pixmap, pill, rad, dark, s, LensStyle::Hover);
    }
    let spec = if selected {
        FontSpec::ui_medium(13.5 * s)
    } else {
        FontSpec::ui(13.5 * s)
    };
    let color = if selected {
        p.accent_text
    } else if hovered {
        p.text
    } else {
        p.text_dim
    };
    let icon_sz = 14.0 * s;
    let icon_x = pill.x as f32 + 12.0 * s;
    let icon_y = y0 as f32 + (h as f32 - icon_sz) * 0.5;
    super::nav_icons::draw_section_icon(pixmap, sec, icon_x, icon_y, icon_sz, color, selected);
    let label_x = icon_x + icon_sz + 8.0 * s;
    draw_spec_vcenter(pixmap, label_x, y0, h, sec.title(), &spec, color);
}

/// 「模型」页顶部子页签：液态玻璃槽内抬升活动透镜。
fn draw_tab(pixmap: &mut Pixmap, panel: &Panel, tab: &super::controls::Tab) {
    let p = panel.palette;
    let s = panel.scale;
    let dark = p.bg[0] < 128;
    let selected = panel.ai_tab == tab.tab;
    let hovered = panel.tab_hover == Some(tab.tab);
    let rad = (tab.rect.h as f32 * 0.46).min(11.0 * s);
    if selected {
        render_glass_lens(pixmap, tab.rect, rad, dark, s, LensStyle::Active);
    } else if hovered {
        render_glass_lens(pixmap, tab.rect, rad, dark, s, LensStyle::Hover);
    }
    let spec = if selected {
        FontSpec::ui_medium(13.0 * s)
    } else {
        FontSpec::ui(13.0 * s)
    };
    let color = if selected {
        p.accent_text
    } else if hovered {
        p.text
    } else {
        p.text_dim
    };
    draw_spec_centered(pixmap, tab.rect, tab.tab.title(), &spec, color);
}

/// 右侧内容区顶部节标题（利落现代无衬线粗体，与液态玻璃光学语言高度一致）。
fn draw_content_header(pixmap: &mut Pixmap, panel: &Panel) {
    let p = panel.palette;
    let s = panel.scale;
    let mut spec = FontSpec::ui_medium(23.0 * s);
    spec.bold = true;
    let x = (NAV_W as f32 + PAD as f32) * s;
    let header_h = (CONTENT_HEADER_H as f32 * s) as i32;
    draw_spec_vcenter(pixmap, x, 0, header_h, panel.section.title(), &spec, p.text);
}

/// 绘制一行：悬停底色 + 标签 + 右侧控件。
fn draw_row(pixmap: &mut Pixmap, panel: &Panel, row: &Row, idx: usize) {
    let p = panel.palette;
    let s = panel.scale;
    let hovered = panel.hover == Some(idx);
    if row.kind == RowKind::Heading {
        // 小标题贴着它下面的那组行，离上一组远：分组只靠留白，不画框也不画线
        let spec = FontSpec::ui_medium(12.0 * s);
        let (_, th) = dwrite::measure(row.label, &spec);
        let x = row.rect.x as f32 + row.label_pad as f32;
        let y = (row.rect.y + row.rect.h) as f32 - 6.0 * s - th;
        dwrite::draw(
            pixmap,
            Point::new(x, y),
            row.label,
            &spec,
            p.text_dim,
            Transform::identity(),
        );
        return;
    }
    if let RowId::Toolbar(slot) = row.id {
        draw_slot_chip(pixmap, panel, row, slot, hovered);
        if panel.focused == Some(row.id) {
            let (ring_rect, radius) = focus_ring_target(panel, row);
            crate::theme::chrome::draw_focus_ring(pixmap, ring_rect, radius, p, s);
        }
        return;
    }
    if hovered
        && !matches!(
            row.kind,
            RowKind::Button | RowKind::About | RowKind::Segmented | RowKind::MultiLineText | RowKind::Stepper
        )
        && !matches!(row.id, RowId::CloudOcrNote | RowId::PrintScreenHint)
    {
        let dark = p.bg[0] < 128;
        render_glass_lens(pixmap, row.hover, 10.0 * s, dark, s, LensStyle::Hover);
    }
    let lx = row.rect.x as f32 + row.label_pad as f32;
    if row.kind != RowKind::Group && !row.label.is_empty() {
        let spec = if row.kind == RowKind::About {
            let mut sp = FontSpec::ui_medium(24.0 * s);
            sp.bold = true;
            sp
        } else {
            FontSpec::ui(LABEL_FONT * s)
        };
        let label = row.label;
        draw_spec_vcenter(pixmap, lx, row.rect.y, row.rect.h, label, &spec, p.text);
    }
    match row.kind {
        RowKind::Toggle => super::widgets::draw_toggle(pixmap, panel, row),
        RowKind::Group => super::toolbar_page::draw_group(pixmap, panel, row, hovered),
        RowKind::KeyCap => super::keycap::draw(pixmap, panel, row, hovered),
        RowKind::Segmented => super::segmented::draw(pixmap, panel, row),
        RowKind::Heading => {}
        RowKind::Readonly => super::widgets::draw_readonly(pixmap, panel, row),
        RowKind::About => draw_about(pixmap, panel, row, hovered),
        RowKind::Button => super::link::draw_button(pixmap, panel, row, hovered),
        RowKind::TextInput => super::textbox::draw(pixmap, panel, row),
        RowKind::MultiLineText => super::multiline::draw(pixmap, panel, row),
        RowKind::Select => super::savepage::draw(pixmap, panel, row),
        RowKind::Stepper => super::widgets::draw_stepper(pixmap, panel, row),
    }
    if panel.focused == Some(row.id) {
        let (ring_rect, radius) = focus_ring_target(panel, row);
        crate::theme::chrome::draw_focus_ring(pixmap, ring_rect, radius, p, s);
    }
}

/// 返回指定行对应的键盘焦点环外框与圆角半径（精准贴合对应控件）。
pub(super) fn focus_ring_target(panel: &Panel, row: &Row) -> (SelRect, f32) {
    let s = panel.scale;
    if let RowId::Toolbar(_) = row.id {
        let inset = (3.0 * s) as i32;
        let chip = SelRect {
            x: row.hover.x + inset,
            y: row.hover.y + inset * 2,
            w: row.hover.w - inset * 2,
            h: row.hover.h - inset * 4,
        };
        return (chip, 8.0 * s);
    }
    match row.kind {
        RowKind::Toggle => {
            let track = super::widgets::toggle_track_rect(panel, row);
            (track, track.h as f32 * 0.5)
        }
        RowKind::Group => (super::toolbar_page::group_box_rect(panel, row), 4.5 * s),
        RowKind::Segmented => (super::segmented::rects(panel, row).0, 9.0 * s),
        RowKind::Stepper => (super::widgets::stepper_rects(panel, row).0, 8.5 * s),
        RowKind::KeyCap => (row.control, 8.0 * s),
        RowKind::Button => (super::link::button_rect(panel, row), 8.0 * s),
        RowKind::About => (super::link::about_button_rect(panel, row), 8.0 * s),
        RowKind::TextInput => (row.control, 8.0 * s),
        RowKind::MultiLineText => (row.control, 10.0 * s),
        RowKind::Select => {
            let val = super::savepage::select_value(panel, row.id);
            (super::savepage::pill_rect(panel, row, val), 8.0 * s)
        }
        RowKind::Readonly | RowKind::Heading => (row.hover, 8.0 * s),
    }
}

/// 工具栏页的显隐项：带图标的标签片。显示中是实底墨色，已隐藏是空底淡色，整片可点。
fn draw_slot_chip(pixmap: &mut Pixmap, panel: &Panel, row: &Row, slot: crate::settings::ToolbarSlot, hovered: bool) {
    use crate::render::icon::{self, Icon};
    use crate::settings::ToolbarSlot as S;
    let (p, s) = (panel.palette, panel.scale);
    let on = panel.config.toolbar.visible(slot);
    let inset = (3.0 * s) as i32;
    let chip = SelRect {
        x: row.hover.x + inset,
        y: row.hover.y + inset * 2,
        w: row.hover.w - inset * 2,
        h: row.hover.h - inset * 4,
    };
    // 显示中的是一块实底，隐藏的只剩淡字：不描边
    let ink = match (on, hovered) {
        (true, _) => p.text,
        (false, true) => p.text_dim,
        (false, false) => p.icon_dim,
    };
    let dark = p.bg[0] < 128;
    if on {
        render_glass_lens(pixmap, chip, 10.0 * s, dark, s, LensStyle::Active);
    } else if hovered {
        render_glass_lens(pixmap, chip, 10.0 * s, dark, s, LensStyle::Hover);
    }
    let glyph = 15.0 * s;
    let gx = chip.x as f32 + 9.0 * s + glyph * 0.5;
    let gy = chip.y as f32 + chip.h as f32 * 0.5;
    if let S::Color(i) = slot
        && let Some(c) = panel.config.swatch_colors.get(i)
    {
        let c = if on { *c } else { [c[0], c[1], c[2], 90] };
        let dot = (10.0 * s) as i32;
        let r = SelRect {
            x: (gx - dot as f32 * 0.5) as i32,
            y: (gy - dot as f32 * 0.5) as i32,
            w: dot,
            h: dot,
        };
        crate::overlay::shape::rounded_rect(pixmap, r, dot as f32 * 0.5, c, None);
    } else {
        use crate::editor::Tool as T;
        let glyph_icon = match slot {
            S::Move => Icon::Move,
            S::Tool(T::Rect) => Icon::Rect,
            S::Tool(T::Arrow) => Icon::Arrow,
            S::Tool(T::Text) => Icon::Text,
            S::Tool(T::Highlight) => Icon::Highlight,
            S::Tool(T::Blur) => Icon::Blur,
            S::Tool(T::Glow) => Icon::Glow,
            S::Tool(T::Number) => Icon::Number,
            S::Tool(T::Line) => Icon::Line,
            S::Tool(T::Ellipse) => Icon::Ellipse,
            S::Tool(T::Freehand) => Icon::Freehand,
            S::Tool(T::Loupe) => Icon::Loupe,
            S::Fill => Icon::Fill,
            S::Line => Icon::Minus,
            S::Undo => Icon::Undo,
            S::Redo => Icon::Redo,
            S::TextRow => Icon::Italic,
            S::Ocr => Icon::Ocr,
            S::Pin => Icon::Pin,
            S::Longshot => Icon::Longshot,
            S::Record => Icon::Record,
            S::Copy => Icon::Check,
            S::Save => Icon::Save,
            S::QuickSave => Icon::QuickSave,
            S::Close => Icon::Cross,
            // 只有渐变色块会走到这里：纯色块在上面已经画成色点
            S::Color(_) => Icon::NavAppearance,
        };
        icon::draw_glyph(pixmap, glyph_icon, gx, gy, glyph, ink);
    }
    let spec = FontSpec::ui(13.5 * s);
    draw_spec_vcenter(
        pixmap,
        gx + glyph * 0.5 + 7.0 * s,
        chip.y,
        chip.h,
        row.label,
        &spec,
        ink,
    );
}

/// 关于行：右侧等宽版本号 + 复制诊断信息按钮。
fn draw_about(pixmap: &mut Pixmap, panel: &Panel, row: &Row, hovered: bool) {
    let text = format!("v{}", env!("CARGO_PKG_VERSION"));
    let btn = super::link::about_button_rect(panel, row);
    let spec = FontSpec::mono(12.5 * panel.scale);
    let (w, _) = dwrite::measure(&text, &spec);
    let x = btn.x as f32 - 12.0 * panel.scale - w;
    draw_spec_vcenter(pixmap, x, row.rect.y, row.rect.h, &text, &spec, panel.palette.text_dim);
    super::link::draw_about_button(pixmap, panel, row, hovered);
}

/// 右侧对齐的说明文本（只读行共用）。
pub(super) fn draw_right_text(pixmap: &mut Pixmap, panel: &Panel, row: &Row, text: &str) {
    let spec = FontSpec::ui(14.0 * panel.scale);
    let (w, _) = dwrite::measure(text, &spec);
    let x = (row.control.x + row.control.w) as f32 - w;
    draw_spec_vcenter(pixmap, x, row.rect.y, row.rect.h, text, &spec, panel.palette.text_dim);
}

/// 按真实字高垂直居中绘制（修正旧 `size * 1.2` 在不同系统字体上的下沉偏差）。
pub(super) fn draw_spec_vcenter(
    pixmap: &mut Pixmap,
    x: f32,
    box_y: i32,
    box_h: i32,
    text: &str,
    spec: &FontSpec,
    color: [u8; 4],
) {
    let (_, th) = dwrite::measure(text, spec);
    let y = box_y as f32 + (box_h as f32 - th) / 2.0;
    dwrite::draw(pixmap, Point::new(x, y), text, spec, color, Transform::identity());
}

/// 在矩形内水平+垂直双居中绘制指定 `FontSpec` 文字。
pub(super) fn draw_spec_centered(pixmap: &mut Pixmap, rect: SelRect, text: &str, spec: &FontSpec, color: [u8; 4]) {
    let (tw, th) = dwrite::measure(text, spec);
    let x = rect.x as f32 + (rect.w as f32 - tw) / 2.0;
    let y = rect.y as f32 + (rect.h as f32 - th) / 2.0;
    dwrite::draw(pixmap, Point::new(x, y), text, spec, color, Transform::identity());
}
