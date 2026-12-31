// SPDX-License-Identifier: GPL-3.0-only
//! 工具栏绘制：把第一行主胶囊与带向上尖角的第二行上下文胶囊渲染到覆盖层像素图。
//! 按钮图标统一由 `crate::render::icon` 绘制（资源见 `assets/icons/ui/`），
//! 这里负责浮动胶囊调度、折叠分组组合按钮、统一静息墨色、选中/悬停态、粗细胶囊、序号第二行、圆形色条与模糊滑条。

use tiny_skia::{FillRule, GradientStop, Paint, PathBuilder, Pixmap, RadialGradient, SpreadMode, Stroke, Transform};

use crate::editor::{
    BadgeMark, BlurMode, GRADIENT_STOPS, GRADIENT_SWATCH, Gradient, SOLID_COUNT, Tool, palette::PRESET_COLORS,
};
use crate::overlay::SelRect;
use crate::overlay::shape::paint_of;
use crate::overlay::toolbar::sizepop::SizeKind;
use crate::overlay::toolbar::{Action, AutoMosaicMode, SecondRow, State, ToolGroup, Toolbar};
use crate::overlay::ui::Ui;
use crate::render::glass::{LensStyle, render_glass_lens};
use crate::render::icon::{self, Icon, IconState};
use crate::render::text::FontSpec;
use crate::theme::Palette;

use super::label::{
    LABEL_SIZE_BASE, centered_text, divider, draw_blur_slider, draw_circle, draw_circle_ring, draw_custom_swatch_cue,
    draw_number_badge_mini, draw_outlined_badge_mark, draw_pill, draw_pill_with_caret, fit_name, left_text,
};
use super::numpop::serial_format_sample;

/// 把手圆点离把手右缘的距离基准值。
const GRIP_DOTS_INSET: f32 = 2.0;

/// 绘制工具栏到像素图。
pub fn render(pixmap: &mut Pixmap, bar: &Toolbar, state: &State, p: &Palette) {
    let (ui, gap) = (bar.ui, bar.gap);
    if bar.first.w > 0 && bar.first.h > 0 {
        if bar.first_clusters.is_empty() {
            draw_pill(pixmap, bar.first, p, ui);
        } else {
            for &cluster in &bar.first_clusters {
                draw_pill(pixmap, cluster, p, ui);
            }
        }
        for x in &bar.dividers {
            divider(
                pixmap,
                x - gap / 2 - 1,
                bar.first.y + ui.px(8.0),
                bar.first.h - ui.px(16.0),
                p,
            );
        }
    }
    if let Some(grip) = bar.grip {
        // 两列三行小圆点；右缘贴着第一个按钮，和按钮之间留出与左缘相同的空
        let (step, r) = (ui.f(4.0), ui.f(1.1));
        let cx = grip.x as f32 + grip.w as f32 - ui.f(GRIP_DOTS_INSET) - step / 2.0;
        let cy = grip.y as f32 + grip.h as f32 / 2.0;
        for col in [-0.5f32, 0.5] {
            for row in [-1.0f32, 0.0, 1.0] {
                draw_circle(pixmap, cx + col * step, cy + row * step, r, p.icon_dim, None);
            }
        }
    }
    if let Some(second) = bar.second {
        let caret_ok = bar.first.h > 0 && second.y >= bar.first.y + bar.first.h;
        match (caret_ok, bar.active_anchor_x) {
            (true, Some(ax)) => draw_pill_with_caret(pixmap, second, ax, p, ui),
            _ => draw_pill(pixmap, second, p, ui),
        }
        for x in &bar.dividers2 {
            divider(
                pixmap,
                x - gap / 2 - 1,
                second.y + ui.px(7.0),
                second.h - ui.px(14.0),
                p,
            );
        }
    }

    let mut i = 0;
    while i < bar.hits.len() {
        let (r, action) = bar.hits[i];
        if let Action::ToolGroup(group) = action
            && let Some((chev_r, Action::ToolGroupMenu(g2))) = bar.hits.get(i + 1).copied()
            && g2 == group
        {
            draw_split_group(pixmap, r, chev_r, group, state, p, ui);
            i += 2;
            continue;
        }
        if action == Action::Ocr
            && let Some((chev_r, Action::OcrMenu)) = bar.hits.get(i + 1).copied()
        {
            draw_split_ocr(pixmap, r, chev_r, state, p, ui);
            i += 2;
            continue;
        }
        draw_item(pixmap, r, action, bar.second_kind, state, p, ui);
        i += 1;
    }
}

/// 折叠分组按钮对应的工具是否正在激活。
fn group_active(group: ToolGroup, tool: Option<Tool>) -> bool {
    let Some(t) = tool else {
        return false;
    };
    super::layout::group_for_tool(t) == Some(group)
}

/// 折叠分组按钮当前展示的图标（优先展示当前激活工具，否则沿用该组最近使用的工具）。
fn group_display_icon(group: ToolGroup, state: &State) -> Icon {
    match group {
        ToolGroup::Shapes => {
            let t = state
                .tool
                .filter(|t| matches!(t, Tool::Rect | Tool::Ellipse | Tool::Glow))
                .unwrap_or(state.last_shape);
            tool_icon(t)
        }
        ToolGroup::Pen => {
            let t = state
                .tool
                .filter(|t| matches!(t, Tool::Freehand | Tool::Highlight))
                .unwrap_or(state.last_pen);
            tool_icon(t)
        }
        ToolGroup::ArrowLine => {
            let t = state
                .tool
                .filter(|t| matches!(t, Tool::Arrow | Tool::Line | Tool::Loupe))
                .unwrap_or(state.last_arrow_line);
            tool_icon(t)
        }
        ToolGroup::Text => Icon::Text,
        ToolGroup::Blur => Icon::Blur,
    }
}

/// 将折叠分组按钮绘制为一体化的 `39px` 胶囊单元（左 `28px` 图标 + 右 `11px` 下三角 `▾`）。
fn draw_split_group(
    pixmap: &mut Pixmap,
    main_r: SelRect,
    chev_r: SelRect,
    group: ToolGroup,
    state: &State,
    p: &Palette,
    ui: Ui,
) {
    let unit = SelRect {
        x: main_r.x,
        y: main_r.y,
        w: (chev_r.x + chev_r.w - main_r.x).max(main_r.w),
        h: main_r.h,
    };
    let active = group_active(group, state.tool);
    let open = state.open_tool_group == Some(group);
    let hover_main = state.hover == Some(Action::ToolGroup(group));
    let hover_chev = state.hover == Some(Action::ToolGroupMenu(group));
    let hovered = hover_main || hover_chev;

    let dark = p.bg[0] < 128;
    let rad = (unit.h as f32 * 0.42).min(ui.f(12.0));
    if active || open {
        render_glass_lens(pixmap, unit, rad, dark, ui.scale(), LensStyle::Active);
    } else if hovered {
        render_glass_lens(pixmap, unit, rad, dark, ui.scale(), LensStyle::Hover);
    }

    if hovered || active || open {
        let sep_h = (unit.h - ui.px(12.0)).max(4);
        divider(pixmap, chev_r.x, unit.y + (unit.h - sep_h) / 2, sep_h, p);
    }

    let icon_color = if active || open { p.accent_text } else { p.icon };
    let icon_state = if active || open {
        IconState::Active
    } else if hovered {
        IconState::Hover
    } else {
        IconState::Rest
    };
    let icon_cx = main_r.x as f32 + main_r.w as f32 * 0.5 + ui.f(0.5);
    let icon_cy = main_r.y as f32 + main_r.h as f32 * 0.5;
    icon::draw_state(
        pixmap,
        group_display_icon(group, state),
        icon_cx,
        icon_cy,
        main_r.w.min(main_r.h) as f32,
        icon_color,
        icon_state,
    );

    let chev_color = if active || open {
        p.accent_text
    } else if hover_chev {
        p.icon
    } else {
        p.icon_dim
    };
    super::line::draw_split_chevron(pixmap, chev_r, chev_color, ui);
}

/// 在识字图标右上角绘制 5px 暖陶土云端指示圆点（附细微底色光环与图标分离）。
fn draw_ocr_cloud_dot(pixmap: &mut Pixmap, main_r: SelRect, halo_bg: [u8; 4], p: &Palette, ui: Ui) {
    let cx = (main_r.x + main_r.w) as f32 - ui.f(5.5);
    let cy = main_r.y as f32 + ui.f(5.5);
    draw_circle(pixmap, cx, cy, ui.f(3.6), halo_bg, None);
    draw_circle(pixmap, cx, cy, ui.f(2.5), p.accent, None);
}

/// 将第一行识字按钮绘制为一体化的 `39px` 分裂胶囊单元（左 `28px` 图标 + 右 `11px` 下三角 `▾`）。
fn draw_split_ocr(pixmap: &mut Pixmap, main_r: SelRect, chev_r: SelRect, state: &State, p: &Palette, ui: Ui) {
    let unit = SelRect {
        x: main_r.x,
        y: main_r.y,
        w: (chev_r.x + chev_r.w - main_r.x).max(main_r.w),
        h: main_r.h,
    };
    let open = state.ocr_menu_open;
    let hover_main = state.hover == Some(Action::Ocr);
    let hover_chev = state.hover == Some(Action::OcrMenu);
    let hovered = hover_main || hover_chev;

    let dark = p.bg[0] < 128;
    let rad = (unit.h as f32 * 0.42).min(ui.f(12.0));
    let halo_bg = if open {
        render_glass_lens(pixmap, unit, rad, dark, ui.scale(), LensStyle::Active);
        p.accent_soft
    } else if hovered {
        render_glass_lens(pixmap, unit, rad, dark, ui.scale(), LensStyle::Hover);
        p.row_hover
    } else {
        p.bg
    };

    if hovered || open {
        let sep_h = (unit.h - ui.px(12.0)).max(4);
        divider(pixmap, chev_r.x, unit.y + (unit.h - sep_h) / 2, sep_h, p);
    }

    let icon_color = if open { p.accent_text } else { p.icon };
    let icon_state = if open {
        IconState::Active
    } else if hovered {
        IconState::Hover
    } else {
        IconState::Rest
    };
    let icon_cx = main_r.x as f32 + main_r.w as f32 * 0.5 + ui.f(0.5);
    let icon_cy = main_r.y as f32 + main_r.h as f32 * 0.5;
    icon::draw_state(
        pixmap,
        Icon::Ocr,
        icon_cx,
        icon_cy,
        main_r.w.min(main_r.h) as f32,
        icon_color,
        icon_state,
    );

    if state.ocr_direct_cloud {
        draw_ocr_cloud_dot(pixmap, main_r, halo_bg, p, ui);
    }

    let chev_color = if open {
        p.accent_text
    } else if hover_chev {
        p.icon
    } else {
        p.icon_dim
    };
    super::line::draw_split_chevron(pixmap, chev_r, chev_color, ui);
}

fn draw_item(
    pixmap: &mut Pixmap,
    r: SelRect,
    action: Action,
    second_kind: SecondRow,
    state: &State,
    p: &Palette,
    ui: Ui,
) {
    let dark = p.bg[0] < 128;
    let cell_rad = (r.h as f32 * 0.42).min(ui.f(12.0));
    let hovered = state.hover == Some(action);
    let custom_bg = matches!(
        action,
        Action::SizePill
            | Action::FontSize
            | Action::GlowOpacity
            | Action::NumberFormatMenu
            | Action::Copy
            | Action::Close
    );
    if hovered && !custom_bg && hoverable(action, state) {
        render_glass_lens(pixmap, r, cell_rad, dark, ui.scale(), LensStyle::Hover);
    }
    match action {
        Action::ToolGroup(group) => {
            let active = group_active(group, state.tool) || state.open_tool_group == Some(group);
            if active {
                render_glass_lens(pixmap, r, cell_rad, dark, ui.scale(), LensStyle::Active);
            }
            let color = if active { p.accent_text } else { p.icon };
            draw_icon(pixmap, group_display_icon(group, state), r, color);
        }
        Action::ToolGroupMenu(group) => {
            let active = group_active(group, state.tool) || state.open_tool_group == Some(group);
            let color = if active { p.accent_text } else { p.icon_dim };
            super::line::draw_split_chevron(pixmap, r, color, ui);
        }
        Action::Tool(tool) => draw_tool_btn(pixmap, r, tool, state, p, ui),
        Action::Eraser => toggle_icon(pixmap, Icon::Eraser, r, state.erasing, p, ui),
        Action::Move => toggle_icon(pixmap, Icon::Move, r, state.tool.is_none() && !state.erasing, p, ui),
        Action::ArrowStyle(style) => {
            let active = state.arrow_style == style;
            if active {
                render_glass_lens(pixmap, r, cell_rad, dark, ui.scale(), LensStyle::Active);
            }
            let color = if active { p.accent_text } else { p.icon };
            super::line::draw_arrow_style_sample(pixmap, r, style, color, ui);
        }
        Action::LineShape(shape) => {
            let active = state.line_shape == shape;
            if active {
                render_glass_lens(pixmap, r, cell_rad, dark, ui.scale(), LensStyle::Active);
            }
            let color = if active { p.accent_text } else { p.icon };
            super::line::draw_line_shape_sample(pixmap, r, shape, color, ui);
        }
        Action::GlowDimLess => draw_icon(pixmap, Icon::Minus, r, p.icon),
        Action::GlowDimMore => draw_icon(pixmap, Icon::Plus, r, p.icon),
        Action::GlowOpacity => {
            draw_clickable_value_pill(
                pixmap,
                r,
                &format!("{}%", state.glow_opacity),
                state.size_pop_open,
                hovered,
                p,
                ui,
            );
        }
        Action::SizePill => draw_size_pill(pixmap, r, second_kind, state, hovered, p, ui),
        Action::NumberStyleMenu => {
            if state.num_style_open {
                render_glass_lens(pixmap, r, cell_rad, dark, ui.scale(), LensStyle::Active);
            }
            let body = if state.num_style_open { p.accent } else { p.icon };
            draw_number_badge_mini(
                pixmap,
                r,
                state.badge_mark,
                state.badge_style,
                state.serial_format,
                state.next_serial,
                body,
                ui,
            );
            let chev_color = if state.num_style_open {
                p.accent_text
            } else {
                p.icon_dim
            };
            super::line::draw_corner_chevron(pixmap, crate::overlay::toolbar::badge_corner(r, ui), chev_color, ui);
        }
        Action::NumberDec => {
            let cx = r.x as f32 + r.w as f32 * 0.5;
            let cy = r.y as f32 + r.h as f32 * 0.5;
            icon::draw_glyph(pixmap, Icon::Minus, cx, cy, ui.f(13.0), p.icon);
        }
        Action::NumberInc => {
            let cx = r.x as f32 + r.w as f32 * 0.5;
            let cy = r.y as f32 + r.h as f32 * 0.5;
            icon::draw_glyph(pixmap, Icon::Plus, cx, cy, ui.f(13.0), p.icon);
        }
        Action::NumberFormatMenu => {
            let style = if state.num_format_open {
                LensStyle::Active
            } else {
                LensStyle::Keycap {
                    hovered,
                    capturing: false,
                }
            };
            render_glass_lens(pixmap, r, cell_rad, dark, ui.scale(), style);
            let text_color = if state.num_format_open { p.accent_text } else { p.text };
            let chev_color = if state.num_format_open {
                p.accent_text
            } else {
                p.icon_dim
            };
            let text_box = SelRect {
                w: (r.w - ui.px(11.0)).max(1),
                ..r
            };
            let spec = FontSpec::ui(ui.f(11.5));
            centered_text(
                pixmap,
                text_box,
                serial_format_sample(state.serial_format),
                &spec,
                text_color,
            );
            super::line::draw_chevron(pixmap, r, chev_color, ui);
        }
        Action::PresetColor(i) => draw_preset_color(pixmap, r, i, second_kind, state, p, ui),
        Action::Color(i) => draw_swatch(pixmap, r, i, state, p, ui),
        Action::ToggleFill => {
            if state.fill_enabled && state.filled {
                render_glass_lens(pixmap, r, cell_rad, dark, ui.scale(), LensStyle::Active);
            }
            draw_icon(pixmap, Icon::Fill, r, toggle_color(state.fill_enabled, state.filled, p));
        }
        Action::LineMenu => {
            let on = !state.line_style.is_solid() || state.line_open;
            if state.line_enabled && on {
                render_glass_lens(pixmap, r, cell_rad, dark, ui.scale(), LensStyle::Active);
            }
            let color = toggle_color(state.line_enabled, on, p);
            let sample = SelRect {
                w: r.w - ui.px(9.0),
                ..r
            };
            super::line::draw_sample(pixmap, sample, state.line_style, color, ui);
            super::line::draw_chevron(pixmap, r, color, ui);
        }
        Action::LineStyle(_)
        | Action::BadgeMenu
        | Action::BadgeMark(_)
        | Action::BadgeStyle(_)
        | Action::SerialFormat(_) => {}
        Action::Undo => draw_icon(pixmap, Icon::Undo, r, if state.can_undo { p.icon } else { p.icon_dim }),
        Action::Redo => draw_icon(pixmap, Icon::Redo, r, if state.can_redo { p.icon } else { p.icon_dim }),
        Action::Ocr => {
            let halo_bg = if state.ocr_menu_open {
                render_glass_lens(pixmap, r, cell_rad, dark, ui.scale(), LensStyle::Active);
                p.accent_soft
            } else if hovered {
                p.row_hover
            } else {
                p.bg
            };
            draw_icon(
                pixmap,
                Icon::Ocr,
                r,
                if state.ocr_menu_open { p.accent_text } else { p.icon },
            );
            if state.ocr_direct_cloud {
                draw_ocr_cloud_dot(pixmap, r, halo_bg, p, ui);
            }
        }
        Action::OcrMenu => {
            let color = if state.ocr_menu_open {
                p.accent_text
            } else if hovered {
                p.icon
            } else {
                p.icon_dim
            };
            super::line::draw_split_chevron(pixmap, r, color, ui);
        }
        Action::Pin => draw_icon(pixmap, Icon::Pin, r, p.icon),
        Action::Longshot => draw_icon(pixmap, Icon::Longshot, r, p.icon),
        Action::Record => draw_icon(pixmap, Icon::Record, r, p.icon),
        Action::Save => draw_icon(pixmap, Icon::Save, r, p.icon),
        Action::MoreMenu => toggle_icon(pixmap, Icon::More, r, state.more_open, p, ui),
        Action::Close => {
            if hovered {
                render_glass_lens(pixmap, r, cell_rad, dark, ui.scale(), LensStyle::TintedDanger);
            }
            draw_icon(pixmap, Icon::Cross, r, if hovered { p.on_accent } else { p.icon });
        }
        Action::Copy => {
            // 整条工具栏唯一的染色液态玻璃主操作按钮（光学湛蓝透光晶体）
            render_glass_lens(pixmap, r, cell_rad, dark, ui.scale(), LensStyle::TintedAccent);
            draw_icon(pixmap, Icon::Check, r, p.on_accent);
        }
        Action::FontPick => {
            if state.font_open {
                render_glass_lens(pixmap, r, cell_rad, dark, ui.scale(), LensStyle::Active);
            }
            let spec = FontSpec::ui(ui.f(LABEL_SIZE_BASE));
            let name = fit_name(&state.font_family, (r.w - ui.px(12.0)) as f32, &spec);
            left_text(
                pixmap,
                r,
                ui.px(6.0),
                &name,
                &spec,
                if state.font_open { p.accent_text } else { p.text },
            );
        }
        Action::ToggleBold => toggle_icon(pixmap, Icon::Bold, r, state.bold, p, ui),
        Action::ToggleItalic => toggle_icon(pixmap, Icon::Italic, r, state.italic, p, ui),
        Action::ToggleTextCard => toggle_icon(pixmap, Icon::TextCard, r, state.text_card_bg, p, ui),
        Action::ToggleTextOutline => toggle_icon(pixmap, Icon::TextOutline, r, state.text_outlined, p, ui),
        Action::ToggleWatermark => toggle_icon(pixmap, Icon::Watermark, r, state.watermark_on, p, ui),
        Action::FontSmaller => draw_icon(pixmap, Icon::Minus, r, p.icon),
        Action::FontLarger => draw_icon(pixmap, Icon::Plus, r, p.icon),
        Action::FontSize => {
            draw_clickable_value_pill(
                pixmap,
                r,
                &SizeKind::FontSize.format_value(state.font_size),
                state.size_pop_open,
                hovered,
                p,
                ui,
            );
        }
        Action::BlurMosaic => toggle_icon(pixmap, Icon::BlurMosaic, r, state.blur_mode == BlurMode::Mosaic, p, ui),
        Action::BlurDiamond => toggle_icon(
            pixmap,
            Icon::BlurDiamond,
            r,
            state.blur_mode == BlurMode::Diamond,
            p,
            ui,
        ),
        Action::BlurHexagon => toggle_icon(
            pixmap,
            Icon::BlurHexagon,
            r,
            state.blur_mode == BlurMode::Hexagon,
            p,
            ui,
        ),
        Action::BlurFrosted => toggle_icon(
            pixmap,
            Icon::BlurFrosted,
            r,
            state.blur_mode == BlurMode::Frosted,
            p,
            ui,
        ),
        Action::BlurGaussian => toggle_icon(
            pixmap,
            Icon::BlurGaussian,
            r,
            state.blur_mode == BlurMode::Gaussian,
            p,
            ui,
        ),
        Action::BlurSolid => toggle_icon(pixmap, Icon::BlurSolid, r, state.blur_mode == BlurMode::Solid, p, ui),
        Action::BlurInpaint => toggle_icon(
            pixmap,
            Icon::BlurInpaint,
            r,
            state.blur_mode == BlurMode::Inpaint,
            p,
            ui,
        ),
        Action::BlurRect => toggle_icon(pixmap, Icon::BlurRect, r, !state.blur_brush, p, ui),
        Action::BlurBrush => toggle_icon(pixmap, Icon::BlurBrush, r, state.blur_brush, p, ui),
        Action::BlurSlider => {
            let active = state.blur_mode.uses_strength() || state.blur_brush;
            draw_blur_slider(pixmap, r, state.blur_radius, active, p, ui);
        }
        Action::BlurSolidAutoBg => toggle_icon(pixmap, Icon::AutoBg, r, state.blur_solid_auto_bg, p, ui),
        Action::BlurSize => {
            let active = state.blur_mode.uses_strength() || state.blur_brush;
            draw_num(
                pixmap,
                r,
                state.blur_radius,
                if active { p.text } else { p.icon_dim },
                ui,
            );
        }
        Action::AutoMosaicPrivacy => {
            draw_auto_mosaic_btn(pixmap, r, Icon::AutoPrivacy, AutoMosaicMode::Privacy, state, p, ui)
        }
        Action::AutoMosaicAvatar => {
            draw_auto_mosaic_btn(pixmap, r, Icon::AutoAvatar, AutoMosaicMode::Avatar, state, p, ui)
        }
        Action::AutoMosaicAll => draw_auto_mosaic_btn(pixmap, r, Icon::AutoAllText, AutoMosaicMode::All, state, p, ui),
    }
}

/// 可点击的数值胶囊（`FontSize` / `GlowOpacity`）：雕塑液态玻璃胶囊，展开时抬升为亮面活动透镜。
fn draw_clickable_value_pill(
    pixmap: &mut Pixmap,
    r: SelRect,
    text: &str,
    open: bool,
    hovered: bool,
    p: &Palette,
    ui: Ui,
) {
    let dark = p.bg[0] < 128;
    let rad = (r.h as f32 * 0.44).min(ui.f(11.0));
    let style = if open {
        LensStyle::Active
    } else {
        LensStyle::Keycap {
            hovered,
            capturing: false,
        }
    };
    render_glass_lens(pixmap, r, rad, dark, ui.scale(), style);
    let color = if open { p.accent_text } else { p.text };
    let spec = FontSpec::mono_medium(ui.f(12.5));
    centered_text(pixmap, r, text, &spec, color);
}

/// 第二行连续粗细 / 大小 / 倍率胶囊：`≡` 图标 + 等宽精确数值（点击展开 `SizePopover`，滚轮即调）。
#[allow(clippy::too_many_arguments)]
fn draw_size_pill(
    pixmap: &mut Pixmap,
    r: SelRect,
    second_kind: SecondRow,
    state: &State,
    hovered: bool,
    p: &Palette,
    ui: Ui,
) {
    let enabled = second_kind == SecondRow::Number || state.stroke_enabled;
    let active = enabled && state.size_pop_open;
    let dark = p.bg[0] < 128;
    let rad = (r.h as f32 * 0.44).min(ui.f(11.0));
    let style = if active {
        LensStyle::Active
    } else {
        LensStyle::Keycap {
            hovered: enabled && hovered,
            capturing: false,
        }
    };
    render_glass_lens(pixmap, r, rad, dark, ui.scale(), style);

    let label = match state.size_kind {
        SizeKind::LineWidth => SizeKind::LineWidth.format_value(state.line_width),
        SizeKind::HighlightWidth => SizeKind::HighlightWidth.format_value(state.highlight_width),
        SizeKind::FontSize => SizeKind::FontSize.format_value(state.font_size),
        SizeKind::NumberSize => SizeKind::NumberSize.format_value(state.number_font_size),
        SizeKind::LoupeZoom => SizeKind::LoupeZoom.format_value(state.loupe_zoom),
        SizeKind::GlowOpacity => SizeKind::GlowOpacity.format_value(state.glow_opacity as f32),
    };

    let icon_color = if !enabled {
        p.icon_dim
    } else if active {
        p.accent_text
    } else {
        p.icon
    };
    let text_color = if !enabled {
        p.icon_dim
    } else if active {
        p.accent_text
    } else {
        p.text
    };

    let icon_cx = r.x as f32 + ui.f(11.5);
    let icon_cy = r.y as f32 + r.h as f32 * 0.5;
    icon::draw_glyph(pixmap, Icon::StrokeWeight, icon_cx, icon_cy, ui.f(14.0), icon_color);

    let val_x = r.x + ui.px(19.0);
    let val_r = SelRect {
        x: val_x,
        y: r.y,
        w: (r.x + r.w - ui.px(3.0) - val_x).max(1),
        h: r.h,
    };
    let font_px = if label.len() >= 5 { 11.0 } else { 12.0 };
    let spec = FontSpec::mono_medium(ui.f(font_px));
    centered_text(pixmap, val_r, &label, &spec, text_color);
}

fn draw_auto_mosaic_btn(
    pixmap: &mut Pixmap,
    r: SelRect,
    icon: Icon,
    mode: AutoMosaicMode,
    state: &State,
    p: &Palette,
    ui: Ui,
) {
    let busy = state.auto_mosaic_busy == Some(mode);
    let active = busy || state.auto_mosaic_active == Some(mode);
    toggle_icon(pixmap, icon, r, active, p, ui);
    if busy {
        let dx = (r.x + r.w) as f32 - ui.f(5.0);
        let dy = r.y as f32 + ui.f(5.0);
        draw_circle(pixmap, dx, dy, ui.f(2.4), p.accent, None);
    }
}

fn hoverable(action: Action, state: &State) -> bool {
    match action {
        Action::Copy | Action::Close | Action::BlurSize | Action::BlurSlider => false,
        Action::AutoMosaicPrivacy | Action::AutoMosaicAvatar | Action::AutoMosaicAll => {
            state.auto_mosaic_busy.is_none()
        }
        Action::SizePill => state.stroke_enabled || state.size_kind == SizeKind::NumberSize,
        Action::PresetColor(_) | Action::Color(_) => state.color_enabled,
        Action::ToggleFill => state.fill_enabled,
        Action::LineMenu => state.line_enabled,
        _ => true,
    }
}

fn draw_num(pixmap: &mut Pixmap, r: SelRect, value: f32, color: [u8; 4], ui: Ui) {
    let spec = FontSpec::mono_medium(ui.f(LABEL_SIZE_BASE));
    centered_text(pixmap, r, &format!("{}", value.round() as i32), &spec, color);
}

fn draw_preset_color(
    pixmap: &mut Pixmap,
    r: SelRect,
    i: usize,
    second_kind: SecondRow,
    state: &State,
    p: &Palette,
    ui: Ui,
) {
    let Some(&c) = PRESET_COLORS.get(i) else { return };
    let (cx, cy) = (r.x as f32 + r.w as f32 * 0.5, r.y as f32 + r.h as f32 * 0.5);
    let rad = (r.w.min(r.h) as f32 * 0.5 - ui.f(2.5)).max(2.0);
    let auto_bg_on = second_kind == SecondRow::Blur && state.blur_solid_auto_bg;
    if state.color_enabled && !auto_bg_on && state.color < SOLID_COUNT && state.colors[state.color][..3] == c[..3] {
        draw_circle_ring(pixmap, cx, cy, rad + ui.f(2.0), p.text, ui);
    }
    let fill = if state.color_enabled { c } else { [c[0], c[1], c[2], 70] };
    draw_circle(pixmap, cx, cy, rad, fill, Some(p.swatch_border));
}

/// 标注工具按钮：统一单色 Editorial 墨线；序号按钮以细线空心圆 `1`/`✓`/`×` 呈现干净单格按钮。
fn draw_tool_btn(pixmap: &mut Pixmap, r: SelRect, tool: Tool, state: &State, p: &Palette, ui: Ui) {
    let active = state.tool == Some(tool);
    let open = tool == Tool::Number && state.badge_open;
    if active || open {
        let dark = p.bg[0] < 128;
        let rad = (r.h as f32 * 0.42).min(ui.f(12.0));
        render_glass_lens(pixmap, r, rad, dark, ui.scale(), LensStyle::Active);
    }
    if tool == Tool::Number {
        let color = if active || open { p.accent_text } else { p.icon };
        let cx = r.x as f32 + r.w as f32 * 0.5;
        let cy = r.y as f32 + r.h as f32 * 0.5;
        let side = r.w.min(r.h) as f32;
        if state.badge_mark == BadgeMark::Num {
            let st = if active || open {
                IconState::Active
            } else {
                IconState::Rest
            };
            icon::draw_state(pixmap, Icon::Number, cx, cy, side, color, st);
        } else {
            draw_outlined_badge_mark(pixmap, cx, cy, side, state.badge_mark, color);
        }
        return;
    }
    let color = if active { p.accent_text } else { p.icon };
    draw_icon_state(
        pixmap,
        tool_icon(tool),
        r,
        color,
        if active { IconState::Active } else { IconState::Rest },
    );
}

/// 第二行自定义纯色圆点与渐变圆点（与 6 快捷色圆点保持完全一致的圆形半径与选中环）。
fn draw_swatch(pixmap: &mut Pixmap, r: SelRect, i: usize, state: &State, p: &Palette, ui: Ui) {
    let (cx, cy) = (r.x as f32 + r.w as f32 * 0.5, r.y as f32 + r.h as f32 * 0.5);
    let rad = (r.w.min(r.h) as f32 * 0.5 - ui.f(2.5)).max(2.0);
    if i >= GRADIENT_SWATCH {
        if state.color_enabled && state.color >= GRADIENT_SWATCH {
            draw_circle_ring(pixmap, cx, cy, rad + ui.f(2.0), p.text, ui);
        }
        let g = if state.color_enabled && state.gradient_enabled {
            state.gradient
        } else {
            Gradient {
                stops: [p.icon_dim; GRADIENT_STOPS],
            }
        };
        draw_gradient_circle(pixmap, cx, cy, rad, &g, p.swatch_border);
    } else {
        let c = state.colors[i];
        let matches_preset = PRESET_COLORS.iter().any(|pc| pc[..3] == c[..3]);
        if !matches_preset {
            if state.color_enabled && state.color == i {
                draw_circle_ring(pixmap, cx, cy, rad + ui.f(2.0), p.text, ui);
            }
            let fill = if state.color_enabled { c } else { [c[0], c[1], c[2], 70] };
            draw_circle(pixmap, cx, cy, rad, fill, Some(p.swatch_border));
        } else {
            let ring = if state.color_enabled { p.text_dim } else { p.icon_dim };
            let plus = if state.color_enabled { p.icon } else { p.icon_dim };
            draw_custom_swatch_cue(pixmap, cx, cy, rad, ring, plus, p.surface, ui);
        }
    }
}

/// 圆形渐变色点：中心暖白、边缘渐变主色 + 1px 细描边。
fn draw_gradient_circle(pixmap: &mut Pixmap, cx: f32, cy: f32, rad: f32, g: &Gradient, border: [u8; 4]) {
    let mut pb = PathBuilder::new();
    pb.push_circle(cx, cy, rad);
    let Some(path) = pb.finish() else {
        return;
    };
    let edge = g.edge();
    let stops = vec![
        GradientStop::new(0.0, tiny_skia::Color::from_rgba8(255, 255, 255, 255)),
        GradientStop::new(1.0, tiny_skia::Color::from_rgba8(edge[0], edge[1], edge[2], edge[3])),
    ];
    let center = tiny_skia::Point { x: cx, y: cy };
    if let Some(shader) = RadialGradient::new(center, 0.0, center, rad, stops, SpreadMode::Pad, Transform::identity()) {
        let paint = Paint {
            shader,
            ..Default::default()
        };
        pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
    }
    let stroke = Stroke {
        width: 1.0,
        ..Default::default()
    };
    pixmap.stroke_path(&path, &paint_of(border), &stroke, Transform::identity(), None);
}

fn tool_icon(tool: Tool) -> Icon {
    match tool {
        Tool::Rect => Icon::Rect,
        Tool::Arrow => Icon::Arrow,
        Tool::Text => Icon::Text,
        Tool::Highlight => Icon::Highlight,
        Tool::Blur => Icon::Blur,
        Tool::Glow => Icon::Glow,
        Tool::Number => Icon::Number,
        Tool::Line => Icon::Line,
        Tool::Ellipse => Icon::Ellipse,
        Tool::Freehand => Icon::Freehand,
        Tool::Loupe => Icon::Loupe,
    }
}

fn draw_icon(pixmap: &mut Pixmap, icon: Icon, r: SelRect, color: [u8; 4]) {
    draw_icon_state(pixmap, icon, r, color, IconState::Rest);
}

fn draw_icon_state(pixmap: &mut Pixmap, icon: Icon, r: SelRect, color: [u8; 4], state: IconState) {
    icon::draw_state(
        pixmap,
        icon,
        r.x as f32 + r.w as f32 * 0.5,
        r.y as f32 + r.h as f32 * 0.5,
        r.w.min(r.h) as f32,
        color,
        state,
    );
}

fn toggle_color(enabled: bool, on: bool, p: &Palette) -> [u8; 4] {
    if !enabled {
        p.icon_dim
    } else if on {
        p.accent_text
    } else {
        p.icon
    }
}

fn toggle_icon(pixmap: &mut Pixmap, icon: Icon, r: SelRect, on: bool, p: &Palette, ui: Ui) {
    if on {
        let dark = p.bg[0] < 128;
        let rad = (r.h as f32 * 0.42).min(ui.f(12.0));
        render_glass_lens(pixmap, r, rad, dark, ui.scale(), LensStyle::Active);
    }
    draw_icon_state(
        pixmap,
        icon,
        r,
        if on { p.accent_text } else { p.icon },
        if on { IconState::Active } else { IconState::Rest },
    );
}
