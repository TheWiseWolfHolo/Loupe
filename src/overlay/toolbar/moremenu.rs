// SPDX-License-Identifier: GPL-3.0-only
//! 第一行末尾 `...` 更多动作菜单: 收纳翻译、表格识别、LaTeX 公式、文档 Markdown、
//! 快速保存、复制 Markdown 图片与导出美化开关。
//! 面板右缘对齐锚点按钮右缘并钳回屏内, 优先在工具栏上方展开, 空间不足时翻到下方。

use tiny_skia::{Pixmap, Transform};

use crate::editor::Point;
use crate::overlay::geometry::{SelRect, in_rect};
use crate::overlay::ui::Ui;
use crate::render::glass::{GlassStyle, LensStyle, render_glass_lens, render_glass_surface};
use crate::render::icon::{self, Icon, IconState};
use crate::render::text::{self as dwrite, FontSpec};
use crate::theme::Palette;

use super::label::left_text;

const MENU_W_BASE: f32 = 256.0;
const ROW_H_BASE: f32 = 30.0;
const PAD_BASE: f32 = 5.0;
const GAP_BASE: f32 = 4.0;
const MARGIN_BASE: f32 = 4.0;
const ROW_INSET_X_BASE: f32 = 4.0;
const LABEL_PAD_BASE: f32 = 32.0;
const SHORTCUT_PAD_BASE: f32 = 8.0;
const LABEL_SHORTCUT_GAP_BASE: f32 = 16.0;

/// 更多菜单条目对应的动作。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MoreAction {
    Private,
    Collect,
    Continue,
    ExactSize,
    Translate,
    TranslateImage,
    TableOcr,
    LatexFormula,
    DocMarkdown,
    QuickSave,
    CopyMdImage,
    ToggleBeautify,
}

/// 更多菜单单行条目。
#[derive(Clone, Debug)]
pub struct MoreMenuEntry {
    pub icon: Icon,
    pub label: &'static str,
    pub shortcut: String,
    pub action: MoreAction,
    pub active: bool,
}

/// 展开中的更多菜单。
#[derive(Clone, Debug)]
pub struct MoreMenu {
    pub rect: SelRect,
    pub entries: Vec<MoreMenuEntry>,
    ui: Ui,
    hover: Option<usize>,
    first: usize,
    visible: usize,
}

impl MoreMenu {
    /// 从 `...` 按钮与工具栏位置展开: 右对齐到锚点按钮并钳回屏内, 优先显示在工具栏上方。
    /// 宽度按实测文案与快捷键动态扩展, 避免中文长标签与组合快捷键重叠。
    pub fn open(entries: Vec<MoreMenuEntry>, anchor: SelRect, bar: SelRect, vw: i32, vh: i32, ui: Ui) -> Self {
        let margin = ui.px(MARGIN_BASE);
        let max_w = (vw - margin * 2).max(ui.px(120.0));
        let w = required_width(&entries, ui).min(max_w);
        let row_h = ui.px(ROW_H_BASE);
        let pad = ui.px(PAD_BASE);
        let visible = entries
            .len()
            .max(1)
            .min(((vh - 2 * margin - 2 * pad) / row_h.max(1)).max(1) as usize);
        let h = row_h * visible as i32 + pad * 2;
        let gap = ui.px(GAP_BASE);

        let right_aligned = anchor.x + anchor.w - w;
        let x = right_aligned.clamp(margin, (vw - w - margin).max(margin));
        let above = bar.y - h - gap;
        let y = if above >= margin {
            above
        } else {
            (bar.y + bar.h + gap).min((vh - h - margin).max(margin))
        };

        Self {
            rect: SelRect { x, y, w, h },
            entries,
            ui,
            hover: None,
            first: 0,
            visible,
        }
    }

    fn row_rect(&self, index: usize) -> SelRect {
        let pad = self.ui.px(PAD_BASE);
        let row_h = self.ui.px(ROW_H_BASE);
        let inset_x = self.ui.px(ROW_INSET_X_BASE);
        SelRect {
            x: self.rect.x + inset_x,
            y: self.rect.y + pad + index.saturating_sub(self.first) as i32 * row_h,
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
        (idx < self.visible && idx + self.first < self.entries.len()).then_some(idx + self.first)
    }

    /// 鼠标是否在菜单内。
    pub(crate) fn scroll(&mut self, x: i32, y: i32, delta: i16) -> bool {
        let old = self.first;
        let lines = (delta.unsigned_abs() as usize / 120).max(1);
        self.first = if delta > 0 {
            self.first.saturating_sub(lines)
        } else {
            (self.first + lines).min(self.entries.len().saturating_sub(self.visible))
        };
        self.hover_at(x, y);
        old != self.first
    }

    pub fn contains(&self, x: i32, y: i32) -> bool {
        in_rect(self.rect, x, y)
    }

    /// 命中条目对应的动作。
    pub fn hit_action(&self, x: i32, y: i32) -> Option<MoreAction> {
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

/// 按最大行宽 (左右内缩 + 图标与文字起点 + 标签宽 + 间距 + 快捷键宽 + 右留白) 计算菜单宽度。
fn required_width(entries: &[MoreMenuEntry], ui: Ui) -> i32 {
    let inset_x = ui.px(ROW_INSET_X_BASE) as f32;
    let label_pad = ui.px(LABEL_PAD_BASE) as f32;
    let shortcut_pad = ui.px(SHORTCUT_PAD_BASE) as f32;
    let min_gap = ui.f(LABEL_SHORTCUT_GAP_BASE);
    let label_spec = FontSpec::ui_medium(ui.f(12.5));
    let key_spec = FontSpec::mono(ui.f(11.0));

    let mut req = ui.f(MENU_W_BASE);
    for entry in entries {
        let label_w = dwrite::measure(entry.label, &label_spec).0;
        let row_w = if entry.shortcut.is_empty() {
            inset_x * 2.0 + label_pad + label_w + shortcut_pad
        } else {
            let key_w = dwrite::measure(&entry.shortcut, &key_spec).0;
            inset_x * 2.0 + label_pad + label_w + min_gap + key_w + shortcut_pad
        };
        req = req.max(row_w);
    }
    req.ceil() as i32
}

/// 绘制更多动作液态玻璃菜单。
pub fn render(pixmap: &mut Pixmap, menu: &MoreMenu, p: &Palette) {
    let ui = menu.ui;
    let dark = p.bg[0] < 128;
    render_glass_surface(pixmap, menu.rect, ui.f(14.0), dark, ui.scale(), GlassStyle::Popover);

    let icon_size = ui.f(16.0);
    let icon_cx_off = ui.f(16.0);
    let label_pad = ui.px(LABEL_PAD_BASE);
    let shortcut_pad = ui.px(SHORTCUT_PAD_BASE);
    let label_spec = FontSpec::ui(ui.f(12.5));
    let label_active_spec = FontSpec::ui_medium(ui.f(12.5));
    let key_spec = FontSpec::mono(ui.f(11.0));

    for (i, entry) in menu.entries.iter().enumerate().skip(menu.first).take(menu.visible) {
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

    fn all_entries(beautify: bool) -> Vec<MoreMenuEntry> {
        vec![
            MoreMenuEntry {
                icon: Icon::Translate,
                label: "翻译选区文字",
                shortcut: String::new(),
                action: MoreAction::Translate,
                active: false,
            },
            MoreMenuEntry {
                icon: Icon::TableOcr,
                label: "表格识别 TSV",
                shortcut: "Shift+Q".to_string(),
                action: MoreAction::TableOcr,
                active: false,
            },
            MoreMenuEntry {
                icon: Icon::Latex,
                label: "LaTeX 公式识别",
                shortcut: String::new(),
                action: MoreAction::LatexFormula,
                active: false,
            },
            MoreMenuEntry {
                icon: Icon::DocMd,
                label: "文档识别 Markdown",
                shortcut: "Shift+E".to_string(),
                action: MoreAction::DocMarkdown,
                active: false,
            },
            MoreMenuEntry {
                icon: Icon::QuickSave,
                label: "快速保存",
                shortcut: "Alt+S".to_string(),
                action: MoreAction::QuickSave,
                active: false,
            },
            MoreMenuEntry {
                icon: Icon::Copy,
                label: "复制 Markdown 图片",
                shortcut: "Ctrl+Shift+C".to_string(),
                action: MoreAction::CopyMdImage,
                active: false,
            },
            MoreMenuEntry {
                icon: Icon::Beautify,
                label: "导出美化圆角",
                shortcut: "B".to_string(),
                action: MoreAction::ToggleBeautify,
                active: beautify,
            },
        ]
    }

    #[test]
    fn menu_right_aligns_to_anchor_and_clamps() {
        let ui = base();
        let (vw, vh) = (1366, 768);
        let anchor = SelRect {
            x: 640,
            y: 420,
            w: 28,
            h: 28,
        };
        let bar = SelRect {
            x: 200,
            y: 420,
            w: 480,
            h: 38,
        };
        let m = MoreMenu::open(all_entries(false), anchor, bar, vw, vh, ui);
        assert_eq!(m.rect.x + m.rect.w, anchor.x + anchor.w, "右缘应对齐锚点按钮");
        assert!(m.rect.y + m.rect.h <= bar.y, "默认应展开在工具栏上方");

        let left_anchor = SelRect {
            x: 20,
            y: 420,
            w: 28,
            h: 28,
        };
        let clamped = MoreMenu::open(all_entries(false), left_anchor, bar, vw, vh, ui);
        assert_eq!(clamped.rect.x, ui.px(MARGIN_BASE), "左越界时应钳回屏内");

        let top_bar = SelRect {
            x: 200,
            y: 10,
            w: 480,
            h: 38,
        };
        let flipped = MoreMenu::open(
            all_entries(false),
            SelRect {
                x: 640,
                y: 10,
                w: 28,
                h: 28,
            },
            top_bar,
            vw,
            vh,
            ui,
        );
        assert!(flipped.rect.y >= top_bar.y + top_bar.h, "贴顶时应翻到下方");
    }

    #[test]
    fn hit_and_hover_map_actions() {
        let mut m = MoreMenu::open(
            all_entries(true),
            SelRect {
                x: 640,
                y: 420,
                w: 28,
                h: 28,
            },
            SelRect {
                x: 200,
                y: 420,
                w: 480,
                h: 38,
            },
            1366,
            768,
            base(),
        );
        for (i, entry) in m.entries.iter().enumerate() {
            let r = m.row_rect(i);
            assert_eq!(m.hit_action(r.x + 12, r.y + r.h / 2), Some(entry.action));
        }
        assert_eq!(m.hit_action(m.rect.x - 2, m.rect.y + 10), None);
        assert_eq!(m.hit_action(m.rect.x + 10, m.rect.y + 1), None);
        assert!(!m.contains(m.rect.x - 1, m.rect.y));

        let r0 = m.row_rect(0);
        let r2 = m.row_rect(2);
        assert!(m.hover_at(r0.x + 8, r0.y + 8));
        assert!(!m.hover_at(r0.x + 14, r0.y + 12));
        assert!(m.hover_at(r2.x + 8, r2.y + 8));
        assert!(m.hover_at(m.rect.x - 8, m.rect.y));
    }

    #[test]
    fn entries_label_and_shortcut_never_overlap() {
        for dpi in [96u32, 144, 192] {
            let ui = Ui::from_dpi(dpi);
            let mut entries = all_entries(true);
            entries[4].shortcut = "Ctrl+Alt+Shift+S".to_string();
            let menu = MoreMenu::open(
                entries,
                SelRect {
                    x: 900,
                    y: 420,
                    w: ui.px(28.0),
                    h: ui.px(28.0),
                },
                SelRect {
                    x: 400,
                    y: 420,
                    w: ui.px(480.0),
                    h: ui.px(38.0),
                },
                2560,
                1440,
                ui,
            );
            let label_spec = FontSpec::ui_medium(ui.f(12.5));
            let key_spec = FontSpec::mono(ui.f(11.0));
            let label_pad = ui.px(LABEL_PAD_BASE) as f32;
            let shortcut_pad = ui.px(SHORTCUT_PAD_BASE) as f32;
            let min_gap = ui.f(LABEL_SHORTCUT_GAP_BASE) - 1.0;

            for (i, entry) in menu.entries.iter().enumerate() {
                let r = menu.row_rect(i);
                let label_right = r.x as f32 + label_pad + dwrite::measure(entry.label, &label_spec).0;
                if !entry.shortcut.is_empty() {
                    let shortcut_left =
                        (r.x + r.w) as f32 - shortcut_pad - dwrite::measure(&entry.shortcut, &key_spec).0;
                    assert!(
                        shortcut_left - label_right >= min_gap,
                        "dpi={dpi} 第 {i} 行 {:?} 与 {:?} 间距不足: gap={:.1}",
                        entry.label,
                        entry.shortcut,
                        shortcut_left - label_right
                    );
                } else {
                    assert!(
                        label_right + shortcut_pad <= (r.x + r.w) as f32 + 1.0,
                        "dpi={dpi} 第 {i} 行 {:?} 溢出右边界",
                        entry.label
                    );
                }
            }
        }
    }

    #[test]
    fn render_paints_entries_and_active_state() {
        let mut m = MoreMenu::open(
            all_entries(true),
            SelRect {
                x: 640,
                y: 420,
                w: 28,
                h: 28,
            },
            SelRect {
                x: 200,
                y: 420,
                w: 480,
                h: 38,
            },
            1366,
            768,
            base(),
        );
        let r1 = m.row_rect(1);
        m.hover_at(r1.x + 8, r1.y + 8);
        for palette in [&crate::theme::LIGHT, &crate::theme::DARK] {
            let mut pm = Pixmap::new((m.rect.x + m.rect.w + 16) as u32, (m.rect.y + m.rect.h + 16) as u32).unwrap();
            render(&mut pm, &m, palette);
            for i in 0..m.entries.len() {
                let r = m.row_rect(i);
                let px = pm.pixel((r.x + 16) as u32, (r.y + r.h / 2) as u32).unwrap();
                assert!(px.alpha() > 0, "第 {i} 行应绘出图标与底板");
            }
        }
    }
}
