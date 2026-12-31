// SPDX-License-Identifier: GPL-3.0-only
//! 第一行工具分组下拉菜单: 点击分组右侧下三角或右键分组按钮时展开。
//! 优先在工具栏上方展开, 顶部空间不足时翻到下方并钳回屏内。

use tiny_skia::{Pixmap, Transform};

use crate::editor::{Point, Tool};
use crate::overlay::geometry::{SelRect, in_rect};
use crate::overlay::ui::Ui;
use crate::render::glass::{GlassStyle, LensStyle, render_glass_lens, render_glass_surface};
use crate::render::icon::{self, Icon, IconState};
use crate::render::text::{self as dwrite, FontSpec};
use crate::theme::Palette;

use super::AutoMosaicMode;
use super::label::left_text;

const MENU_W_BASE: f32 = 180.0;
const ROW_H_BASE: f32 = 30.0;
const PAD_BASE: f32 = 5.0;
const GAP_BASE: f32 = 4.0;
const MARGIN_BASE: f32 = 4.0;

/// 第一行折叠工具分组类别。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ToolGroup {
    Shapes,
    Pen,
    ArrowLine,
    Text,
    Blur,
}

/// 分组下拉条目对应的动作。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ToolMenuAction {
    Tool(Tool),
    Watermark,
    AutoMosaic(AutoMosaicMode),
}

/// 分组下拉单行条目数据。
#[derive(Clone, Debug)]
pub struct ToolMenuEntry {
    pub icon: Icon,
    pub label: &'static str,
    pub shortcut: String,
    pub action: ToolMenuAction,
    pub active: bool,
}

/// 展开中的第一行工具分组下拉菜单。
#[derive(Clone, Debug)]
pub struct ToolMenu {
    pub group: ToolGroup,
    pub rect: SelRect,
    pub entries: Vec<ToolMenuEntry>,
    ui: Ui,
    hover: Option<usize>,
}

impl ToolMenu {
    /// 从分组按钮与工具栏位置展开: 优先显示在工具栏上方, 空间不足时翻到下方并钳回屏内。
    pub fn open(
        group: ToolGroup,
        entries: Vec<ToolMenuEntry>,
        anchor: SelRect,
        bar: SelRect,
        vw: i32,
        vh: i32,
        ui: Ui,
    ) -> Self {
        let w = ui.px(MENU_W_BASE);
        let row_h = ui.px(ROW_H_BASE);
        let pad = ui.px(PAD_BASE);
        let h = row_h * entries.len().max(1) as i32 + pad * 2;
        let margin = ui.px(MARGIN_BASE);
        let gap = ui.px(GAP_BASE);

        let centered = anchor.x + anchor.w / 2 - w / 2;
        let x = centered.clamp(margin, (vw - w - margin).max(margin));
        let above = bar.y - h - gap;
        let y = if above >= margin {
            above
        } else {
            (bar.y + bar.h + gap).min((vh - h - margin).max(margin))
        };

        Self {
            group,
            rect: SelRect { x, y, w, h },
            entries,
            ui,
            hover: None,
        }
    }

    fn row_rect(&self, index: usize) -> SelRect {
        let pad = self.ui.px(PAD_BASE);
        let row_h = self.ui.px(ROW_H_BASE);
        let inset_x = self.ui.px(4.0);
        SelRect {
            x: self.rect.x + inset_x,
            y: self.rect.y + pad + index as i32 * row_h,
            w: (self.rect.w - inset_x * 2).max(1),
            h: row_h,
        }
    }

    fn hit_row(&self, x: i32, y: i32) -> Option<usize> {
        if !in_rect(self.rect, x, y) {
            return None;
        }
        let dy = y - (self.rect.y + self.ui.px(PAD_BASE));
        if dy < 0 {
            return None;
        }
        let idx = (dy / self.ui.px(ROW_H_BASE)) as usize;
        (idx < self.entries.len()).then_some(idx)
    }

    /// 鼠标是否在菜单矩形内。
    pub fn contains(&self, x: i32, y: i32) -> bool {
        in_rect(self.rect, x, y)
    }

    /// 命中条目对应的动作。
    pub fn hit_action(&self, x: i32, y: i32) -> Option<ToolMenuAction> {
        self.hit_row(x, y).map(|i| self.entries[i].action)
    }

    /// 更新悬停行; 仅在变化时返回 `true`。
    pub fn hover_at(&mut self, x: i32, y: i32) -> bool {
        let next = self.hit_row(x, y);
        let changed = next != self.hover;
        self.hover = next;
        changed
    }
}

/// 绘制第一行工具分组液态玻璃下拉菜单。
pub fn render(pixmap: &mut Pixmap, menu: &ToolMenu, p: &Palette) {
    let ui = menu.ui;
    let dark = p.bg[0] < 128;
    render_glass_surface(pixmap, menu.rect, ui.f(14.0), dark, ui.scale(), GlassStyle::Popover);

    let icon_size = ui.f(16.0);
    let icon_cx_off = ui.f(16.0);
    let label_pad = ui.px(32.0);
    let shortcut_pad = ui.px(8.0);
    let label_spec = FontSpec::ui(ui.f(12.5));
    let label_active_spec = FontSpec::ui_medium(ui.f(12.5));
    let key_spec = FontSpec::mono(ui.f(11.0));

    for (i, entry) in menu.entries.iter().enumerate() {
        let r = menu.row_rect(i);
        let hovered = menu.hover == Some(i);
        if entry.active {
            render_glass_lens(pixmap, r, ui.f(8.0), dark, ui.scale(), LensStyle::Active);
        } else if hovered {
            render_glass_lens(pixmap, r, ui.f(8.0), dark, ui.scale(), LensStyle::Hover);
        }

        let icon_color = if entry.active { p.accent_text } else { p.icon };
        let icon_state = if entry.active {
            IconState::Active
        } else if hovered {
            IconState::Hover
        } else {
            IconState::Rest
        };
        let cx = r.x as f32 + icon_cx_off;
        let cy = r.y as f32 + r.h as f32 * 0.5;
        icon::draw_glyph_state(pixmap, entry.icon, cx, cy, icon_size, icon_color, icon_state);

        let text_color = if entry.active { p.accent_text } else { p.text };
        let spec = if entry.active { &label_active_spec } else { &label_spec };
        left_text(pixmap, r, label_pad, entry.label, spec, text_color);

        if !entry.shortcut.is_empty() {
            let (sw, sh) = dwrite::measure(&entry.shortcut, &key_spec);
            let sx = (r.x + r.w - shortcut_pad) as f32 - sw;
            let sy = r.y as f32 + (r.h as f32 - sh) * 0.5;
            dwrite::draw(
                pixmap,
                Point::new(sx, sy),
                &entry.shortcut,
                &key_spec,
                p.text_dim,
                Transform::identity(),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Ui {
        Ui::from_dpi(96)
    }

    fn sample_entries() -> Vec<ToolMenuEntry> {
        vec![
            ToolMenuEntry {
                icon: Icon::Rect,
                label: "矩形",
                shortcut: "1".to_string(),
                action: ToolMenuAction::Tool(Tool::Rect),
                active: true,
            },
            ToolMenuEntry {
                icon: Icon::Ellipse,
                label: "椭圆",
                shortcut: "2".to_string(),
                action: ToolMenuAction::Tool(Tool::Ellipse),
                active: false,
            },
            ToolMenuEntry {
                icon: Icon::Glow,
                label: "聚光灯",
                shortcut: "G".to_string(),
                action: ToolMenuAction::Tool(Tool::Glow),
                active: false,
            },
        ]
    }

    #[test]
    fn menu_prefers_above_and_flips_below_near_top() {
        let ui = base();
        let (vw, vh) = (1366, 768);
        let anchor = SelRect {
            x: 240,
            y: 400,
            w: 39,
            h: 28,
        };
        let bar = SelRect {
            x: 200,
            y: 400,
            w: 480,
            h: 38,
        };
        let above = ToolMenu::open(ToolGroup::Shapes, sample_entries(), anchor, bar, vw, vh, ui);
        assert!(above.rect.y + above.rect.h <= bar.y, "默认应展开在工具栏上方");

        let top_bar = SelRect {
            x: 200,
            y: 8,
            w: 480,
            h: 38,
        };
        let top_anchor = SelRect {
            x: 240,
            y: 8,
            w: 39,
            h: 28,
        };
        let below = ToolMenu::open(ToolGroup::Shapes, sample_entries(), top_anchor, top_bar, vw, vh, ui);
        assert!(below.rect.y >= top_bar.y + top_bar.h, "贴顶时应翻到工具栏下方");

        let edge_anchor = SelRect {
            x: 4,
            y: 400,
            w: 39,
            h: 28,
        };
        let edge = ToolMenu::open(ToolGroup::Shapes, sample_entries(), edge_anchor, bar, vw, vh, ui);
        assert!(edge.rect.x >= 4 && edge.rect.x + edge.rect.w <= vw);

        let hidpi = ToolMenu::open(
            ToolGroup::Shapes,
            sample_entries(),
            SelRect {
                x: 480,
                y: 800,
                w: 78,
                h: 56,
            },
            SelRect {
                x: 400,
                y: 800,
                w: 960,
                h: 76,
            },
            2732,
            1536,
            Ui::from_dpi(192),
        );
        assert_eq!(hidpi.rect.w, above.rect.w * 2);
        assert_eq!(hidpi.rect.h, above.rect.h * 2);
    }

    #[test]
    fn hit_and_hover_map_entries() {
        let mut menu = ToolMenu::open(
            ToolGroup::Shapes,
            sample_entries(),
            SelRect {
                x: 240,
                y: 400,
                w: 39,
                h: 28,
            },
            SelRect {
                x: 200,
                y: 400,
                w: 480,
                h: 38,
            },
            1366,
            768,
            base(),
        );
        for (i, entry) in menu.entries.iter().enumerate() {
            let r = menu.row_rect(i);
            assert_eq!(menu.hit_action(r.x + 12, r.y + r.h / 2), Some(entry.action));
        }
        assert_eq!(menu.hit_action(menu.rect.x - 5, menu.rect.y + 10), None);
        assert_eq!(menu.hit_action(menu.rect.x + 10, menu.rect.y + 1), None);
        assert!(!menu.contains(menu.rect.x - 1, menu.rect.y));

        let r0 = menu.row_rect(0);
        let r1 = menu.row_rect(1);
        assert!(menu.hover_at(r0.x + 8, r0.y + 8));
        assert!(!menu.hover_at(r0.x + 12, r0.y + 10));
        assert!(menu.hover_at(r1.x + 8, r1.y + 8));
        assert!(menu.hover_at(menu.rect.x - 10, menu.rect.y));
    }

    #[test]
    fn render_paints_entries() {
        let mut menu = ToolMenu::open(
            ToolGroup::Blur,
            vec![
                ToolMenuEntry {
                    icon: Icon::Blur,
                    label: "马赛克 / 模糊",
                    shortcut: "M".to_string(),
                    action: ToolMenuAction::Tool(Tool::Blur),
                    active: true,
                },
                ToolMenuEntry {
                    icon: Icon::AutoPrivacy,
                    label: "隐私智能打码",
                    shortcut: String::new(),
                    action: ToolMenuAction::AutoMosaic(AutoMosaicMode::Privacy),
                    active: false,
                },
                ToolMenuEntry {
                    icon: Icon::Watermark,
                    label: "置顶水印",
                    shortcut: String::new(),
                    action: ToolMenuAction::Watermark,
                    active: false,
                },
            ],
            SelRect {
                x: 300,
                y: 400,
                w: 39,
                h: 28,
            },
            SelRect {
                x: 200,
                y: 400,
                w: 480,
                h: 38,
            },
            1366,
            768,
            base(),
        );
        let r1 = menu.row_rect(1);
        menu.hover_at(r1.x + 8, r1.y + 8);
        for palette in [&crate::theme::LIGHT, &crate::theme::DARK] {
            let mut pm = Pixmap::new(
                (menu.rect.x + menu.rect.w + 16) as u32,
                (menu.rect.y + menu.rect.h + 16) as u32,
            )
            .unwrap();
            render(&mut pm, &menu, palette);
            for i in 0..menu.entries.len() {
                let r = menu.row_rect(i);
                let px = pm.pixel((r.x + 16) as u32, (r.y + r.h / 2) as u32).unwrap();
                assert!(px.alpha() > 0, "第 {i} 行应有像素");
            }
        }
    }
}
