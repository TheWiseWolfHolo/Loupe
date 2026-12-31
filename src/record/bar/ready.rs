// SPDX-License-Identifier: GPL-3.0-only
//! 录屏就绪状态：第一行选格式、开始或取消，第二行是本次录制的选项。

use super::*;
use crate::overlay::barkit::{self, Kind};

/// 第二行选项及其宽度；声音两项只在 MP4 下出现。
const OPTIONS: [(Button, f32); 7] = [
    (Button::FrameRate, 62.0),
    (Button::Quality, 46.0),
    (Button::CursorToggle, 46.0),
    (Button::KeystrokeToggle, 46.0),
    (Button::CountdownToggle, 70.0),
    (Button::SystemAudio, 68.0),
    (Button::Microphone, 56.0),
];

pub(super) fn buttons(w: i32, ui: Ui, format: RecordFormat) -> Vec<(SelRect, Button)> {
    let pad = ui.px(PAD_BASE);
    let gap = ui.px(GAP_BASE);
    let pill_h = ui.px(PILL_H_BASE);
    let pill_y = (ui.px(BAR_H_BASE) - pill_h) / 2;
    let icon_w = ui.px(BTN_ICON_BASE);
    let cancel_x = w - pad - icon_w;
    let seg_h = ui.px(SEG_H_BASE);
    let seg_y = (ui.px(BAR_H_BASE) - seg_h) / 2;
    let inset = ui.px(2.0);
    let mut items = Vec::with_capacity(12);
    let mut x = pad + inset;
    for (fmt, width) in [
        (RecordFormat::Gif, 42.0),
        (RecordFormat::Webp, 50.0),
        (RecordFormat::Mp4, 42.0),
    ] {
        let width = ui.px(width);
        items.push((
            SelRect {
                x,
                y: seg_y,
                w: width,
                h: seg_h,
            },
            Button::Format(fmt),
        ));
        x += width + inset;
    }
    let start_w = ui.px(84.0);
    items.push((
        SelRect {
            x: cancel_x - gap - start_w,
            y: pill_y,
            w: start_w,
            h: pill_h,
        },
        Button::Start,
    ));
    items.push((
        SelRect {
            x: cancel_x,
            y: pill_y,
            w: icon_w,
            h: pill_h,
        },
        Button::Cancel,
    ));
    let row2_y = ui.px(BAR_H_BASE) - ui.px(2.0);
    let mut left = pad;
    for (button, width) in OPTIONS {
        let mp4_only = matches!(button, Button::SystemAudio | Button::Microphone);
        if mp4_only && format != RecordFormat::Mp4 {
            continue;
        }
        let width = ui.px(width);
        items.push((
            SelRect {
                x: left,
                y: row2_y,
                w: width,
                h: seg_h,
            },
            button,
        ));
        left += width + gap;
    }
    items
}

pub(super) fn render(
    pixmap: &mut Pixmap,
    bar: &BarLayout,
    buttons: &[(SelRect, Button)],
    state: &BarState<'_>,
    p: &Palette,
) {
    let ui = bar.ui;
    let pad = ui.px(PAD_BASE);
    let pill_h = ui.px(PILL_H_BASE);
    let pill_y = (ui.px(BAR_H_BASE) - pill_h) / 2;

    // 格式分段槽
    let seg_w = ui.px(42.0) + ui.px(50.0) + ui.px(42.0) + ui.px(2.0) * 4;
    let trough = SelRect {
        x: pad,
        y: pill_y,
        w: seg_w,
        h: pill_h,
    };
    rounded_rect(pixmap, trough, ui.f(PILL_R_BASE), p.surface, Some(p.border));

    for &(r, btn) in buttons {
        let hovered = state.hover == Some(btn);
        let prefs = &state.prefs;
        match btn {
            Button::Format(fmt) => {
                let active = fmt == prefs.default_format;
                if active {
                    rounded_rect(pixmap, r, ui.f(SEG_R_BASE), p.bg, Some(p.border));
                }
                let color = if active || hovered { p.text } else { p.text_dim };
                barkit::label_in(pixmap, r, fmt.label(), ui, color);
            }
            Button::FrameRate => {
                barkit::button(pixmap, r, &format!("{} 帧/秒", prefs.fps), Kind::Quiet, hovered, ui, p);
            }
            Button::Quality => barkit::button(pixmap, r, prefs.quality.label(), Kind::Quiet, hovered, ui, p),
            Button::CursorToggle => barkit::toggle(pixmap, r, "鼠标", prefs.cursor_highlight, hovered, ui, p),
            Button::KeystrokeToggle => barkit::toggle(
                pixmap,
                r,
                crate::record::keystroke::key_label(),
                prefs.keystroke_echo,
                hovered,
                ui,
                p,
            ),
            Button::CountdownToggle => barkit::toggle(pixmap, r, "3 秒倒数", prefs.countdown_3s, hovered, ui, p),
            Button::SystemAudio => barkit::toggle(pixmap, r, "系统声音", prefs.system_audio, hovered, ui, p),
            Button::Microphone => barkit::toggle(pixmap, r, "麦克风", prefs.microphone, hovered, ui, p),
            Button::Start => barkit::button(pixmap, r, "开始录制", Kind::Primary, hovered, ui, p),
            Button::Cancel => draw_cancel_btn(pixmap, r, hovered, ui, p),
            _ => {}
        }
    }
}
