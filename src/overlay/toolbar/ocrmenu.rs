// SPDX-License-Identifier: GPL-3.0-only
//! 第一行识字按钮右侧下三角展开的引擎选择菜单:
//! 支持直接切换「本地离线 / Mistral OCR / 视觉模型」, 未配置的云端通道置灰显示「未配置」且不可点击。
//! 面板居中对齐识字分裂按钮并钳回屏内, 优先在工具栏上方展开, 空间不足时翻到下方。

use tiny_skia::{Pixmap, Transform};

use crate::editor::Point;
use crate::overlay::geometry::{SelRect, in_rect};
use crate::overlay::ui::Ui;
use crate::render::glass::{GlassStyle, LensStyle, render_glass_lens, render_glass_surface};
use crate::render::text::{self as dwrite, FontSpec};
use crate::theme::Palette;
use crate::translate::CloudOcrEngine;

use super::label::{draw_circle, left_text};

const MENU_W_BASE: f32 = 188.0;
const ROW_H_BASE: f32 = 30.0;
const PAD_BASE: f32 = 5.0;
const GAP_BASE: f32 = 4.0;
const MARGIN_BASE: f32 = 4.0;
const ROW_INSET_X_BASE: f32 = 4.0;
const DOT_CX_BASE: f32 = 14.0;
const LABEL_PAD_BASE: f32 = 26.0;
const TAG_PAD_BASE: f32 = 10.0;
const LABEL_TAG_GAP_BASE: f32 = 16.0;

/// 识字引擎下拉单行条目。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OcrMenuEntry {
    pub engine: CloudOcrEngine,
    pub label: &'static str,
    pub tag: &'static str,
    pub enabled: bool,
    pub active: bool,
}

/// 展开中的识字引擎下拉菜单。
#[derive(Clone, Debug)]
pub struct OcrMenu {
    pub rect: SelRect,
    pub entries: Vec<OcrMenuEntry>,
    ui: Ui,
    hover: Option<usize>,
}

impl OcrMenu {
    /// 按当前配置与运行态构造 3 条标准引擎行:
    /// 1) 本地离线 (始终可用, 右侧标签「离线」)
    /// 2) Mistral OCR (已配置密钥时可用, 否则置灰「未配置」)
    /// 3) 视觉模型 (已配置翻译模型接口时可用, 否则置灰「未配置」)
    pub fn build_entries(
        active_engine: CloudOcrEngine,
        direct_cloud: bool,
        mistral_configured: bool,
        vision_configured: bool,
    ) -> Vec<OcrMenuEntry> {
        let effective_active = if direct_cloud {
            match active_engine {
                CloudOcrEngine::MistralOcr if mistral_configured => CloudOcrEngine::MistralOcr,
                CloudOcrEngine::VisionLlm if vision_configured => CloudOcrEngine::VisionLlm,
                CloudOcrEngine::Local => {
                    if mistral_configured {
                        CloudOcrEngine::MistralOcr
                    } else if vision_configured {
                        CloudOcrEngine::VisionLlm
                    } else {
                        CloudOcrEngine::Local
                    }
                }
                _ => CloudOcrEngine::Local,
            }
        } else {
            CloudOcrEngine::Local
        };
        vec![
            OcrMenuEntry {
                engine: CloudOcrEngine::Local,
                label: "本地离线",
                tag: "离线",
                enabled: true,
                active: effective_active == CloudOcrEngine::Local,
            },
            OcrMenuEntry {
                engine: CloudOcrEngine::MistralOcr,
                label: "Mistral OCR",
                tag: if mistral_configured { "云端" } else { "未配置" },
                enabled: mistral_configured,
                active: mistral_configured && effective_active == CloudOcrEngine::MistralOcr,
            },
            OcrMenuEntry {
                engine: CloudOcrEngine::VisionLlm,
                label: "视觉模型",
                tag: if vision_configured { "云端" } else { "未配置" },
                enabled: vision_configured,
                active: vision_configured && effective_active == CloudOcrEngine::VisionLlm,
            },
        ]
    }

    /// 从识字分裂按钮与工具栏位置展开: 居中对齐锚点并钳回屏内, 优先显示在工具栏上方。
    pub fn open(entries: Vec<OcrMenuEntry>, anchor: SelRect, bar: SelRect, vw: i32, vh: i32, ui: Ui) -> Self {
        let margin = ui.px(MARGIN_BASE);
        let max_w = (vw - margin * 2).max(ui.px(120.0));
        let w = required_width(&entries, ui).min(max_w);
        let row_h = ui.px(ROW_H_BASE);
        let pad = ui.px(PAD_BASE);
        let h = row_h * entries.len().max(1) as i32 + pad * 2;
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
            rect: SelRect { x, y, w, h },
            entries,
            ui,
            hover: None,
        }
    }

    pub(crate) fn row_rect(&self, index: usize) -> SelRect {
        let pad = self.ui.px(PAD_BASE);
        let row_h = self.ui.px(ROW_H_BASE);
        let inset_x = self.ui.px(ROW_INSET_X_BASE);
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

    /// 命中可用条目时返回对应引擎; 禁用条目 (未配置) 不可点击, 返回 `None`。
    pub fn hit_engine(&self, x: i32, y: i32) -> Option<CloudOcrEngine> {
        let idx = self.hit_row(x, y)?;
        let entry = self.entries[idx];
        entry.enabled.then_some(entry.engine)
    }

    /// 更新悬停行 (禁用行不高亮); 仅在变化时返回 `true`。
    pub fn hover_at(&mut self, x: i32, y: i32) -> bool {
        let next = self.hit_row(x, y).filter(|&i| self.entries[i].enabled);
        let changed = next != self.hover;
        self.hover = next;
        changed
    }
}

/// 按实测文字与右侧标签宽度动态计算面板宽度, 防止高 DPI 下挤字或重叠。
fn required_width(entries: &[OcrMenuEntry], ui: Ui) -> i32 {
    let inset_x = ui.px(ROW_INSET_X_BASE) as f32;
    let label_pad = ui.px(LABEL_PAD_BASE) as f32;
    let tag_pad = ui.px(TAG_PAD_BASE) as f32;
    let min_gap = ui.f(LABEL_TAG_GAP_BASE);
    let label_spec = FontSpec::ui_medium(ui.f(12.5));
    let tag_spec = FontSpec::ui(ui.f(11.0));

    let mut req = ui.f(MENU_W_BASE);
    for entry in entries {
        let label_w = dwrite::measure(entry.label, &label_spec).0;
        let row_w = if entry.tag.is_empty() {
            inset_x * 2.0 + label_pad + label_w + tag_pad
        } else {
            let tag_w = dwrite::measure(entry.tag, &tag_spec).0;
            inset_x * 2.0 + label_pad + label_w + min_gap + tag_w + tag_pad
        };
        req = req.max(row_w);
    }
    req.ceil() as i32
}

/// 绘制液态玻璃识字引擎下拉菜单。
pub fn render(pixmap: &mut Pixmap, menu: &OcrMenu, p: &Palette) {
    let ui = menu.ui;
    let dark = p.bg[0] < 128;
    render_glass_surface(pixmap, menu.rect, ui.f(14.0), dark, ui.scale(), GlassStyle::Popover);

    let dot_cx_off = ui.f(DOT_CX_BASE);
    let dot_r = ui.f(2.8);
    let label_pad = ui.px(LABEL_PAD_BASE);
    let tag_pad = ui.px(TAG_PAD_BASE);
    let label_spec = FontSpec::ui(ui.f(12.5));
    let label_active_spec = FontSpec::ui_medium(ui.f(12.5));
    let tag_spec = FontSpec::ui(ui.f(11.0));

    for (i, entry) in menu.entries.iter().enumerate() {
        let r = menu.row_rect(i);
        let hovered = entry.enabled && menu.hover == Some(i);
        if entry.active && entry.enabled {
            render_glass_lens(pixmap, r, ui.f(8.0), dark, ui.scale(), LensStyle::Active);
        } else if hovered {
            render_glass_lens(pixmap, r, ui.f(8.0), dark, ui.scale(), LensStyle::Hover);
        }

        if entry.active && entry.enabled {
            let cx = r.x as f32 + dot_cx_off;
            let cy = r.y as f32 + r.h as f32 * 0.5;
            draw_circle(pixmap, cx, cy, dot_r, p.accent, None);
        }

        let text_color = if !entry.enabled {
            p.icon_dim
        } else if entry.active {
            p.accent_text
        } else {
            p.text
        };
        let spec = if entry.active && entry.enabled {
            &label_active_spec
        } else {
            &label_spec
        };
        left_text(pixmap, r, label_pad, entry.label, spec, text_color);

        if !entry.tag.is_empty() {
            let (tw, th) = dwrite::measure(entry.tag, &tag_spec);
            let tx = (r.x + r.w - tag_pad) as f32 - tw;
            let ty = r.y as f32 + (r.h as f32 - th) * 0.5;
            let tag_color = if !entry.enabled {
                p.icon_dim
            } else if entry.active {
                p.accent_text
            } else {
                p.text_dim
            };
            dwrite::draw(
                pixmap,
                Point::new(tx, ty),
                entry.tag,
                &tag_spec,
                tag_color,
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

    #[test]
    fn menu_prefers_above_flips_below_and_clamps_horizontally() {
        let ui = base();
        let (vw, vh) = (1366, 768);
        let entries = OcrMenu::build_entries(CloudOcrEngine::MistralOcr, true, true, false);
        let anchor = SelRect {
            x: 520,
            y: 420,
            w: 39,
            h: 28,
        };
        let bar = SelRect {
            x: 200,
            y: 420,
            w: 520,
            h: 38,
        };
        let above = OcrMenu::open(entries.clone(), anchor, bar, vw, vh, ui);
        assert!(above.rect.y + above.rect.h <= bar.y, "默认应展开在工具栏上方");
        assert!(above.rect.x >= 4 && above.rect.x + above.rect.w <= vw - 4);

        let top_bar = SelRect {
            x: 200,
            y: 8,
            w: 520,
            h: 38,
        };
        let top_anchor = SelRect {
            x: 520,
            y: 8,
            w: 39,
            h: 28,
        };
        let below = OcrMenu::open(entries.clone(), top_anchor, top_bar, vw, vh, ui);
        assert!(below.rect.y >= top_bar.y + top_bar.h, "贴顶时应翻到工具栏下方");

        let right_anchor = SelRect {
            x: vw - 40,
            y: 420,
            w: 39,
            h: 28,
        };
        let clamped_right = OcrMenu::open(entries.clone(), right_anchor, bar, vw, vh, ui);
        assert!(clamped_right.rect.x + clamped_right.rect.w <= vw - ui.px(MARGIN_BASE));

        let left_anchor = SelRect {
            x: 2,
            y: 420,
            w: 39,
            h: 28,
        };
        let clamped_left = OcrMenu::open(entries, left_anchor, bar, vw, vh, ui);
        assert_eq!(clamped_left.rect.x, ui.px(MARGIN_BASE));
    }

    #[test]
    fn disabled_unconfigured_rows_ignore_clicks_and_hover() {
        let entries = OcrMenu::build_entries(CloudOcrEngine::MistralOcr, true, true, false);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].label, "本地离线");
        assert_eq!(entries[0].tag, "离线");
        assert!(entries[0].enabled && !entries[0].active);

        assert_eq!(entries[1].label, "Mistral OCR");
        assert!(entries[1].enabled && entries[1].active);

        assert_eq!(entries[2].label, "视觉模型");
        assert_eq!(entries[2].tag, "未配置");
        assert!(!entries[2].enabled && !entries[2].active);

        let mut menu = OcrMenu::open(
            entries,
            SelRect {
                x: 420,
                y: 420,
                w: 39,
                h: 28,
            },
            SelRect {
                x: 200,
                y: 420,
                w: 520,
                h: 38,
            },
            1366,
            768,
            base(),
        );

        let r0 = menu.row_rect(0);
        let r1 = menu.row_rect(1);
        let r2 = menu.row_rect(2);
        assert_eq!(menu.hit_engine(r0.x + 12, r0.y + r0.h / 2), Some(CloudOcrEngine::Local));
        assert_eq!(
            menu.hit_engine(r1.x + 12, r1.y + r1.h / 2),
            Some(CloudOcrEngine::MistralOcr)
        );
        assert_eq!(menu.hit_engine(r2.x + 12, r2.y + r2.h / 2), None, "未配置行不可点击");
        assert!(menu.contains(r2.x + 12, r2.y + r2.h / 2));

        // 悬停可用行触发高亮, 移到未配置行时清空高亮
        assert!(menu.hover_at(r0.x + 12, r0.y + r0.h / 2));
        assert_eq!(menu.hover, Some(0));
        assert!(menu.hover_at(r2.x + 12, r2.y + r2.h / 2));
        assert_eq!(menu.hover, None, "禁用行不应显示悬停态");
        assert!(!menu.hover_at(r2.x + 20, r2.y + r2.h / 2));
    }

    #[test]
    fn render_paints_all_rows_without_overlap() {
        for dpi in [96u32, 144, 192] {
            let ui = Ui::from_dpi(dpi);
            let entries = OcrMenu::build_entries(CloudOcrEngine::MistralOcr, true, true, false);
            let mut menu = OcrMenu::open(
                entries,
                SelRect {
                    x: 500,
                    y: 420,
                    w: ui.px(39.0),
                    h: ui.px(28.0),
                },
                SelRect {
                    x: 200,
                    y: 420,
                    w: ui.px(520.0),
                    h: ui.px(38.0),
                },
                2560,
                1440,
                ui,
            );
            let r0 = menu.row_rect(0);
            menu.hover_at(r0.x + 10, r0.y + r0.h / 2);

            let label_spec = FontSpec::ui_medium(ui.f(12.5));
            let tag_spec = FontSpec::ui(ui.f(11.0));
            let label_pad = ui.px(LABEL_PAD_BASE) as f32;
            let tag_pad = ui.px(TAG_PAD_BASE) as f32;
            for (i, entry) in menu.entries.iter().enumerate() {
                let r = menu.row_rect(i);
                let label_right = r.x as f32 + label_pad + dwrite::measure(entry.label, &label_spec).0;
                let tag_left = (r.x + r.w) as f32 - tag_pad - dwrite::measure(entry.tag, &tag_spec).0;
                assert!(
                    tag_left - label_right >= ui.f(LABEL_TAG_GAP_BASE) - 1.0,
                    "dpi={dpi} 第 {i} 行标签与右侧状态间距不足"
                );
            }

            for palette in [&crate::theme::LIGHT, &crate::theme::DARK] {
                let mut pm = Pixmap::new(
                    (menu.rect.x + menu.rect.w + 16) as u32,
                    (menu.rect.y + menu.rect.h + 16) as u32,
                )
                .unwrap();
                render(&mut pm, &menu, palette);
                for i in 0..menu.entries.len() {
                    let r = menu.row_rect(i);
                    let px = pm.pixel((r.x + r.w / 2) as u32, (r.y + r.h / 2) as u32).unwrap();
                    assert!(px.alpha() > 0, "第 {i} 行应有像素");
                }
            }
        }
    }
}
