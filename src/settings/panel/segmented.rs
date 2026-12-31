// SPDX-License-Identifier: GPL-3.0-only
//! 分段选择行：一行一个设置项，互斥选项并排，当前项是抬起的胶囊。
//! 选项文字、当前值和点击后的去向都在这里，绘制与命中共用 `rects`。

use tiny_skia::Pixmap;

use crate::overlay::geometry::{SelRect, in_rect};
use crate::render::glass::{GlassStyle, LensStyle, render_glass_lens, render_glass_surface};
use crate::render::text::{self as dwrite, FontSpec};
use crate::settings::{DoubleClickAction, OcrAfterCopy, PinDoubleClick, PinPosition, ThemeSetting, UiScale};

use super::Panel;
use super::controls::{Item, Row, RowId, RowKind};
use super::draw::draw_spec_centered;

const THEMES: [RowId; 3] = [RowId::ThemeFollow, RowId::ThemeLight, RowId::ThemeDark];

fn options(id: RowId) -> &'static [&'static str] {
    match id {
        RowId::ThemeFollow => &["跟随系统", "浅色", "深色"],
        RowId::UiScaleAuto => &["自动", "100%", "125%", "150%", "175%", "200%"],
        RowId::PinPosCenter => &["截图原位", "屏幕中间"],
        RowId::PinDoubleClick => &["收成缩略图", "关闭贴图"],
        RowId::DoubleClick => &["复制", "贴到屏幕"],
        RowId::OcrAfterCopy => &["退出", "贴出文字", "留在选字态"],
        RowId::TranslateFormat => &["OpenAI Chat", "OpenAI Responses", "Gemini", "Claude"],
        RowId::TranslateVision => &["先本地识字", "直接识图"],
        RowId::TranslateThinking => &["关闭", "最低", "低", "中", "高", "模型默认"],
        RowId::CloudOcrEngine => &["本地离线", "视觉模型", "Mistral OCR"],
        RowId::PromptSlot => &["文本翻译", "看图直译", "云端 OCR", "公式识别"],
        id => super::tuning_page::options(id).unwrap_or(&[]),
    }
}

pub(super) fn option_count(id: RowId) -> usize {
    options(id).len()
}

pub(super) fn current(panel: &Panel, id: RowId) -> usize {
    let cfg = &panel.config;
    match id {
        RowId::ThemeFollow => match cfg.theme {
            ThemeSetting::Follow => 0,
            ThemeSetting::Light => 1,
            ThemeSetting::Dark => 2,
        },
        RowId::UiScaleAuto => UiScale::ALL.iter().position(|m| *m == cfg.ui_scale).unwrap_or(0),
        RowId::PinPosCenter => usize::from(cfg.pin_position == PinPosition::Center),
        RowId::PinDoubleClick => usize::from(cfg.pin_double_click == PinDoubleClick::Close),
        RowId::DoubleClick => usize::from(cfg.double_click_action == DoubleClickAction::Pin),
        RowId::OcrAfterCopy => match cfg.ocr_after_copy {
            OcrAfterCopy::Close => 0,
            OcrAfterCopy::PinText => 1,
            OcrAfterCopy::Stay => 2,
        },
        RowId::TranslateFormat => crate::translate::ApiFormat::ALL
            .iter()
            .position(|f| *f == cfg.translate.format)
            .unwrap_or(0),
        RowId::TranslateVision => usize::from(cfg.translate.vision_translate),
        RowId::TranslateThinking => crate::translate::Thinking::ALL
            .iter()
            .position(|t| *t == cfg.translate.thinking)
            .unwrap_or(0),
        RowId::CloudOcrEngine => crate::translate::CloudOcrEngine::ALL
            .iter()
            .position(|e| *e == cfg.cloud_ocr.engine)
            .unwrap_or(0),
        RowId::PromptSlot => super::controls::PromptSlot::ALL
            .iter()
            .position(|s| *s == panel.prompt_slot)
            .unwrap_or(0),
        id => super::tuning_page::current(panel, id),
    }
}

/// 分段行第 `i` 项对应的分发动作 ID（鼠标点击与键盘左右调节共用）。
pub(super) fn target_for_index(id: RowId, i: usize) -> RowId {
    match id {
        RowId::ThemeFollow => THEMES[i % THEMES.len()],
        RowId::UiScaleAuto => super::controls::ui_scale_row(UiScale::ALL[i % UiScale::ALL.len()]),
        RowId::OcrAfterCopy => RowId::OcrAfterCopyPick(i as u8),
        RowId::TranslateFormat | RowId::TranslateThinking => {
            RowId::TranslatePick(id == RowId::TranslateThinking, i as u8)
        }
        RowId::CloudOcrEngine => RowId::CloudOcrPick(i as u8),
        RowId::PromptSlot => RowId::PromptSlotPick(i as u8),
        id if super::tuning_page::options(id).is_some() => {
            let at = super::tuning_page::SEG_ROWS.iter().position(|r| *r == id).unwrap_or(0);
            RowId::TunePick(at as u8, i as u8)
        }
        // 两个选项的行沿用原有的切换动作
        id => id,
    }
}

/// 各选项的矩形（常规行右对齐到控件区右缘；提示词槽位撑满整宽四等分）与外框。
pub(super) fn rects(panel: &Panel, row: &Row) -> (SelRect, Vec<SelRect>) {
    let s = panel.scale;
    let inset = (3.0 * s) as i32;
    if row.id == RowId::PromptSlot {
        let count = options(row.id).len().max(1) as i32;
        let frame = row.control;
        let inner_w = (frame.w - inset * 2).max(count);
        let base_w = inner_w / count;
        let rem = inner_w - base_w * count;
        let mut x = frame.x + inset;
        let segs = (0..count)
            .map(|i| {
                let w = base_w + i32::from(i == count - 1) * rem;
                let r = SelRect {
                    x,
                    y: frame.y + inset,
                    w,
                    h: frame.h - inset * 2,
                };
                x += w;
                r
            })
            .collect();
        return (frame, segs);
    }
    let spec = FontSpec::ui_medium(13.0 * s);
    let pad = (12.0 * s) as i32;
    let h = (26.0 * s) as i32;
    let widths: Vec<i32> = options(row.id)
        .iter()
        .map(|t| (dwrite::measure(t, &spec).0 as i32 + pad * 2).max((48.0 * s) as i32))
        .collect();
    let total = widths.iter().sum::<i32>() + inset * 2;
    let frame = SelRect {
        x: row.control.x + row.control.w - total,
        y: row.rect.y + (row.rect.h - h) / 2,
        w: total,
        h,
    };
    let mut x = frame.x + inset;
    let segs = widths
        .into_iter()
        .map(|w| {
            let r = SelRect {
                x,
                y: frame.y + inset,
                w,
                h: h - inset * 2,
            };
            x += w;
            r
        })
        .collect();
    (frame, segs)
}

pub(super) fn draw(pixmap: &mut Pixmap, panel: &Panel, row: &Row) {
    let (p, s) = (panel.palette, panel.scale);
    let dark = p.bg[0] < 128;
    let (frame, segs) = rects(panel, row);
    if dark {
        render_glass_surface(pixmap, frame, frame.h as f32 * 0.48, true, s, GlassStyle::Dock);
    } else {
        render_glass_lens(
            pixmap,
            frame,
            frame.h as f32 * 0.48,
            false,
            s,
            LensStyle::Field { focused: false },
        );
    }
    let on = current(panel, row.id);
    let spec = FontSpec::ui_medium(13.0 * s);
    for (i, (seg, text)) in segs.iter().zip(options(row.id)).enumerate() {
        if i == on {
            render_glass_lens(pixmap, *seg, seg.h as f32 * 0.46, dark, s, LensStyle::Active);
        }
        let ink = if i == on { p.accent_text } else { p.text_dim };
        draw_spec_centered(pixmap, *seg, text, &spec, ink);
    }
}

/// 点击落在分段行上时返回 `Some`：内层是要执行的行动作，`None` 表示点在当前项或空隙上。
pub(super) fn hit(panel: &Panel, x: i32, y: i32) -> Option<Option<RowId>> {
    let layout = panel.layout();
    let row = layout.items.iter().find_map(|item| match item {
        Item::Row(r) if r.kind == RowKind::Segmented && in_rect(r.rect, x, y) => Some(r),
        _ => None,
    })?;
    let (_, segs) = rects(panel, row);
    let picked = segs.iter().position(|seg| in_rect(*seg, x, y));
    Some(
        picked
            .filter(|i| *i != current(panel, row.id))
            .map(|i| target_for_index(row.id, i)),
    )
}
