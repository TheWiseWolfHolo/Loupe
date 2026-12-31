// SPDX-License-Identifier: GPL-3.0-only
//! 序号第二行弹出控件:
//! - `NumberStylePopover`: 横向条带, 展示 5 种徽标外观样式 + 竖分隔线 + 对勾 / 叉号形态。
//! - `NumberFormatMenu`: 5 种序号格式下拉 (`1.2.3`, `A.B.C`, `a.b.c`, `I.II.III`, `一.二.三`)。

use tiny_skia::Pixmap;

use crate::editor::{BadgeMark, BadgeStyle, Point, SerialFormat};
use crate::overlay::geometry::{SelRect, in_rect};
use crate::overlay::ui::Ui;
use crate::render;
use crate::render::glass::{GlassStyle, LensStyle, render_glass_lens, render_glass_surface};
use crate::render::text::FontSpec;
use crate::theme::Palette;

use super::label::{centered_text, divider, draw_pill};
use super::menu::Menu;

const CELL_BASE: f32 = 28.0;
const RENUMBER_W_BASE: f32 = 42.0;
const CELL_GAP_BASE: f32 = 3.0;
const SEP_W_BASE: f32 = 9.0;
const STRIP_PAD_BASE: f32 = 5.0;
const BAR_GAP_BASE: f32 = 6.0;
const MARGIN_BASE: f32 = 4.0;
const FORMAT_MENU_W_BASE: f32 = 104.0;

/// 徽标样式弹出条的单元格命中结果。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NumberStyleHit {
    Style(BadgeStyle),
    Mark(BadgeMark),
    /// 一键按创建顺序重排全部数字序号为 `1..=N`。
    Renumber,
}

/// 展开中的徽标样式、勾叉形态与一键重排横向条带。
#[derive(Clone, Debug)]
pub struct NumberStylePopover {
    pub rect: SelRect,
    cells: Vec<(SelRect, NumberStyleHit)>,
    divider_x: i32,
    divider2_x: i32,
    ui: Ui,
    hover: Option<usize>,
}

impl NumberStylePopover {
    /// 从锚点按钮与工具栏包围矩形展开: 优先在工具栏下方展开, 空间不足时翻到上方并钳回屏内。
    pub fn open(anchor: SelRect, bar: SelRect, vw: i32, vh: i32, ui: Ui) -> Self {
        let cell = ui.px(CELL_BASE);
        let renumber_w = ui.px(RENUMBER_W_BASE);
        let gap = ui.px(CELL_GAP_BASE);
        let sep_w = ui.px(SEP_W_BASE);
        let pad = ui.px(STRIP_PAD_BASE);
        let margin = ui.px(MARGIN_BASE);
        let vgap = ui.px(BAR_GAP_BASE);

        let n_styles = BadgeStyle::ALL.len() as i32;
        let styles_w = n_styles * cell + (n_styles - 1).max(0) * gap;
        let marks_w = 2 * cell + gap;
        let w = pad * 2 + styles_w + sep_w + marks_w + sep_w + renumber_w;
        let h = pad * 2 + cell;

        let centered = anchor.x + anchor.w / 2 - w / 2;
        let x = centered.clamp(margin, (vw - w - margin).max(margin));
        let below_y = bar.y + bar.h + vgap;
        let above_y = bar.y - h - vgap;
        let y = if below_y + h <= vh - margin {
            below_y
        } else if above_y >= margin {
            above_y
        } else {
            below_y.clamp(margin, (vh - h - margin).max(margin))
        };

        let mut cells = Vec::with_capacity(BadgeStyle::ALL.len() + 3);
        let mut cx = x + pad;
        let cy = y + pad;
        for (i, &style) in BadgeStyle::ALL.iter().enumerate() {
            cells.push((
                SelRect {
                    x: cx,
                    y: cy,
                    w: cell,
                    h: cell,
                },
                NumberStyleHit::Style(style),
            ));
            cx += cell;
            if i + 1 < BadgeStyle::ALL.len() {
                cx += gap;
            }
        }
        let divider_x = cx + sep_w / 2;
        cx += sep_w;
        for (i, mark) in [BadgeMark::Check, BadgeMark::Cross].iter().enumerate() {
            cells.push((
                SelRect {
                    x: cx,
                    y: cy,
                    w: cell,
                    h: cell,
                },
                NumberStyleHit::Mark(*mark),
            ));
            cx += cell;
            if i == 0 {
                cx += gap;
            }
        }
        let divider2_x = cx + sep_w / 2;
        cx += sep_w;
        cells.push((
            SelRect {
                x: cx,
                y: cy,
                w: renumber_w,
                h: cell,
            },
            NumberStyleHit::Renumber,
        ));

        Self {
            rect: SelRect { x, y, w, h },
            cells,
            divider_x,
            divider2_x,
            ui,
            hover: None,
        }
    }

    fn hit_index(&self, x: i32, y: i32) -> Option<usize> {
        self.cells.iter().position(|(r, _)| in_rect(*r, x, y))
    }

    /// 鼠标是否在弹出条内。
    pub fn contains(&self, x: i32, y: i32) -> bool {
        in_rect(self.rect, x, y)
    }

    /// 命中某个样式或符号单元格。
    pub fn hit(&self, x: i32, y: i32) -> Option<NumberStyleHit> {
        self.hit_index(x, y).map(|i| self.cells[i].1)
    }

    /// 更新悬停单元格; 仅在变化时返回 `true`。
    pub fn hover_at(&mut self, x: i32, y: i32) -> bool {
        let next = self.hit_index(x, y);
        let changed = next != self.hover;
        self.hover = next;
        changed
    }
}

/// 绘制徽标外观样式与勾叉形态弹出条。
pub fn render_style_popover(
    pixmap: &mut Pixmap,
    pop: &NumberStylePopover,
    current_mark: BadgeMark,
    current_style: BadgeStyle,
    p: &Palette,
) {
    let ui = pop.ui;
    let dark = p.bg[0] < 128;
    draw_pill(pixmap, pop.rect, p, ui);
    let div_y = pop.rect.y + ui.px(8.0);
    let div_h = (pop.rect.h - ui.px(16.0)).max(1);
    divider(pixmap, pop.divider_x, div_y, div_h, p);
    divider(pixmap, pop.divider2_x, div_y, div_h, p);

    let renumber_spec = FontSpec::ui_medium(ui.f(11.5));
    for (i, &(cell, hit)) in pop.cells.iter().enumerate() {
        let active = match hit {
            NumberStyleHit::Style(s) => current_mark == BadgeMark::Num && current_style == s,
            NumberStyleHit::Mark(m) => current_mark == m,
            NumberStyleHit::Renumber => false,
        };
        let hovered = pop.hover == Some(i);
        if active {
            render_glass_lens(pixmap, cell, ui.f(8.0), dark, ui.scale(), LensStyle::Active);
        } else if hovered {
            render_glass_lens(pixmap, cell, ui.f(8.0), dark, ui.scale(), LensStyle::Hover);
        }

        match hit {
            NumberStyleHit::Style(style) => {
                let center = Point::new(cell.x as f32 + cell.w as f32 * 0.5, cell.y as f32 + cell.h as f32 * 0.5);
                let radius = cell.w.min(cell.h) as f32 * 0.34;
                let body = if active { p.accent } else { p.icon };
                let ink = render::contrast_ink(body);
                render::badge_style_preview(pixmap, center, radius, style, body, ink);
            }
            NumberStyleHit::Mark(mark) => {
                let center = Point::new(cell.x as f32 + cell.w as f32 * 0.5, cell.y as f32 + cell.h as f32 * 0.5);
                let radius = cell.w.min(cell.h) as f32 * 0.34;
                let body = if active { p.accent } else { p.icon };
                let ink = render::contrast_ink(body);
                render::badge_preview(pixmap, center, radius, mark.sample(), body, ink);
            }
            NumberStyleHit::Renumber => {
                let color = if hovered { p.accent_text } else { p.text };
                centered_text(pixmap, cell, "重排", &renumber_spec, color);
            }
        }
    }
}

/// 展开中的序号格式下拉菜单 (5 种序列)。
#[derive(Clone, Debug)]
pub struct NumberFormatMenu {
    menu: Menu,
}

impl NumberFormatMenu {
    /// 从格式按钮与工具栏位置展开。
    pub fn open(anchor: SelRect, bar: SelRect, vw: i32, vh: i32, ui: Ui) -> Self {
        Self {
            menu: Menu::open(anchor, bar, SerialFormat::ALL.len(), FORMAT_MENU_W_BASE, vw, vh, ui),
        }
    }

    /// 菜单包围矩形 (脏区与互斥判断用)。
    pub fn rect(&self) -> SelRect {
        self.menu.rect
    }

    /// 鼠标是否在菜单内。
    pub fn contains(&self, x: i32, y: i32) -> bool {
        self.menu.contains(x, y)
    }

    /// 命中某项序号格式。
    pub fn hit(&self, x: i32, y: i32) -> Option<SerialFormat> {
        self.menu.hit_row(x, y).and_then(|i| SerialFormat::ALL.get(i).copied())
    }

    /// 更新悬停项; 仅在变化时返回 `true`。
    pub fn hover_at(&mut self, x: i32, y: i32) -> bool {
        self.menu.hover_at(x, y)
    }
}

/// 序号格式下拉与第二行按钮共用的紧凑示例文案。
pub fn serial_format_sample(fmt: SerialFormat) -> &'static str {
    match fmt {
        SerialFormat::Arabic => "1.2.3",
        SerialFormat::UpperAlpha => "A.B.C",
        SerialFormat::LowerAlpha => "a.b.c",
        SerialFormat::Roman => "I.II.III",
        SerialFormat::Chinese => "一.二.三",
    }
}

/// 绘制液态玻璃序号格式下拉菜单。
pub fn render_format_menu(pixmap: &mut Pixmap, menu: &NumberFormatMenu, current: SerialFormat, p: &Palette) {
    let ui = menu.menu.ui();
    let dark = p.bg[0] < 128;
    render_glass_surface(
        pixmap,
        menu.menu.rect,
        ui.f(13.0),
        dark,
        ui.scale(),
        GlassStyle::Popover,
    );
    let pad_x = ui.px(3.0);
    let spec_regular = FontSpec::ui(ui.f(12.0));
    let spec_active = FontSpec::ui_medium(ui.f(12.0));

    for (i, &fmt) in SerialFormat::ALL.iter().enumerate() {
        let raw = menu.menu.row_rect(i);
        let r = SelRect {
            x: raw.x + pad_x,
            y: raw.y,
            w: (raw.w - pad_x * 2).max(1),
            h: raw.h,
        };
        let active = fmt == current;
        let hovered = menu.menu.hover() == Some(i);
        if active {
            render_glass_lens(pixmap, r, ui.f(8.0), dark, ui.scale(), LensStyle::Active);
        } else if hovered {
            render_glass_lens(pixmap, r, ui.f(8.0), dark, ui.scale(), LensStyle::Hover);
        }
        let spec = if active { &spec_active } else { &spec_regular };
        let color = if active { p.accent_text } else { p.text };
        centered_text(pixmap, r, serial_format_sample(fmt), spec, color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Ui {
        Ui::from_dpi(96)
    }

    #[test]
    fn style_popover_layout_and_hits() {
        let ui = base();
        let (vw, vh) = (1366, 768);
        let anchor = SelRect {
            x: 240,
            y: 200,
            w: 28,
            h: 28,
        };
        let bar = SelRect {
            x: 200,
            y: 200,
            w: 420,
            h: 34,
        };
        let mut pop = NumberStylePopover::open(anchor, bar, vw, vh, ui);
        assert_eq!(pop.cells.len(), 8);
        assert!(pop.rect.y >= bar.y + bar.h, "空间充足时应优先在工具栏下方展开");
        assert!(pop.divider_x > pop.cells[4].0.x + pop.cells[4].0.w);
        assert!(pop.divider_x < pop.cells[5].0.x);
        assert!(pop.divider2_x > pop.cells[6].0.x + pop.cells[6].0.w);
        assert!(pop.divider2_x < pop.cells[7].0.x);

        for (i, &style) in BadgeStyle::ALL.iter().enumerate() {
            let r = pop.cells[i].0;
            assert_eq!(
                pop.hit(r.x + r.w / 2, r.y + r.h / 2),
                Some(NumberStyleHit::Style(style))
            );
        }
        let chk = pop.cells[5].0;
        let crs = pop.cells[6].0;
        let rnm = pop.cells[7].0;
        assert_eq!(
            pop.hit(chk.x + chk.w / 2, chk.y + chk.h / 2),
            Some(NumberStyleHit::Mark(BadgeMark::Check))
        );
        assert_eq!(
            pop.hit(crs.x + crs.w / 2, crs.y + crs.h / 2),
            Some(NumberStyleHit::Mark(BadgeMark::Cross))
        );
        assert_eq!(
            pop.hit(rnm.x + rnm.w / 2, rnm.y + rnm.h / 2),
            Some(NumberStyleHit::Renumber)
        );
        assert_eq!(pop.hit(pop.divider_x, pop.rect.y + pop.rect.h / 2), None);
        assert_eq!(pop.hit(pop.divider2_x, pop.rect.y + pop.rect.h / 2), None);
        assert!(!pop.contains(pop.rect.x - 1, pop.rect.y));

        assert!(pop.hover_at(chk.x + 4, chk.y + 4));
        assert!(!pop.hover_at(chk.x + 8, chk.y + 8));
        assert!(pop.hover_at(crs.x + 4, crs.y + 4));

        let bottom_bar = SelRect {
            x: 200,
            y: 720,
            w: 420,
            h: 34,
        };
        let flipped = NumberStylePopover::open(
            SelRect {
                x: 240,
                y: 720,
                w: 28,
                h: 28,
            },
            bottom_bar,
            vw,
            vh,
            ui,
        );
        assert!(flipped.rect.y + flipped.rect.h <= bottom_bar.y, "贴底时应翻到上方");

        let hidpi = NumberStylePopover::open(
            SelRect {
                x: 480,
                y: 400,
                w: 56,
                h: 56,
            },
            SelRect {
                x: 400,
                y: 400,
                w: 840,
                h: 68,
            },
            2732,
            1536,
            Ui::from_dpi(192),
        );
        assert_eq!(hidpi.rect.w, pop.rect.w * 2);
        assert_eq!(hidpi.rect.h, pop.rect.h * 2);
    }

    #[test]
    fn format_menu_samples_and_hits() {
        assert_eq!(serial_format_sample(SerialFormat::Arabic), "1.2.3");
        assert_eq!(serial_format_sample(SerialFormat::UpperAlpha), "A.B.C");
        assert_eq!(serial_format_sample(SerialFormat::LowerAlpha), "a.b.c");
        assert_eq!(serial_format_sample(SerialFormat::Roman), "I.II.III");
        assert_eq!(serial_format_sample(SerialFormat::Chinese), "一.二.三");

        let mut menu = NumberFormatMenu::open(
            SelRect {
                x: 320,
                y: 400,
                w: 62,
                h: 28,
            },
            SelRect {
                x: 200,
                y: 400,
                w: 420,
                h: 34,
            },
            1366,
            768,
            base(),
        );
        assert!(menu.contains(menu.rect().x + 10, menu.rect().y + 10));
        assert!(!menu.contains(menu.rect().x - 1, menu.rect().y + 10));
        for (i, &fmt) in SerialFormat::ALL.iter().enumerate() {
            let r = menu.menu.row_rect(i);
            assert_eq!(menu.hit(r.x + 10, r.y + r.h / 2), Some(fmt));
        }
        assert_eq!(menu.hit(menu.rect().x - 5, menu.rect().y + 10), None);
        let r0 = menu.menu.row_rect(0);
        let r1 = menu.menu.row_rect(1);
        assert!(menu.hover_at(r0.x + 8, r0.y + 8));
        assert!(!menu.hover_at(r0.x + 10, r0.y + 10));
        assert!(menu.hover_at(r1.x + 8, r1.y + 8));
    }

    #[test]
    fn render_style_and_format_popovers_paint_ink() {
        let mut style_pop = NumberStylePopover::open(
            SelRect {
                x: 240,
                y: 200,
                w: 28,
                h: 28,
            },
            SelRect {
                x: 200,
                y: 200,
                w: 420,
                h: 34,
            },
            1366,
            768,
            base(),
        );
        let c1 = style_pop.cells[1].0;
        style_pop.hover_at(c1.x + 4, c1.y + 4);

        let mut fmt_menu = NumberFormatMenu::open(
            SelRect {
                x: 320,
                y: 400,
                w: 62,
                h: 28,
            },
            SelRect {
                x: 200,
                y: 400,
                w: 420,
                h: 34,
            },
            1366,
            768,
            base(),
        );
        let r2 = fmt_menu.menu.row_rect(2);
        fmt_menu.hover_at(r2.x + 8, r2.y + 8);

        for palette in [&crate::theme::LIGHT, &crate::theme::DARK] {
            let mut pm = Pixmap::new(
                (style_pop.rect.x + style_pop.rect.w + 16) as u32,
                (style_pop.rect.y + style_pop.rect.h + 16) as u32,
            )
            .unwrap();
            render_style_popover(&mut pm, &style_pop, BadgeMark::Num, BadgeStyle::FilledCircle, palette);
            for (i, (cell, _)) in style_pop.cells.iter().enumerate() {
                let px = pm
                    .pixel((cell.x + cell.w / 2) as u32, (cell.y + cell.h / 2) as u32)
                    .unwrap();
                assert!(px.alpha() > 0, "样式第 {i} 格应有像素");
            }

            let mut fm = Pixmap::new(
                (fmt_menu.rect().x + fmt_menu.rect().w + 16) as u32,
                (fmt_menu.rect().y + fmt_menu.rect().h + 16) as u32,
            )
            .unwrap();
            render_format_menu(&mut fm, &fmt_menu, SerialFormat::Roman, palette);
            for i in 0..SerialFormat::ALL.len() {
                let r = fmt_menu.menu.row_rect(i);
                let px = fm.pixel((r.x + r.w / 2) as u32, (r.y + r.h / 2) as u32).unwrap();
                assert!(px.alpha() > 0, "格式第 {i} 行应有像素");
            }
        }
    }
}
