// SPDX-License-Identifier: GPL-3.0-only
//! 「细节」页：截图、贴图和录屏按键提示的细节偏好。
//! 每个分段行就是「几个候选值里挑一个」，候选值和文案放在同一张表里，绘制、命中和写回共用。

use super::Panel;
use super::controls::RowId;
use crate::settings::tuning::PinMiddleClick;

const BORDER: [u8; 4] = [1, 2, 3, 4];
const DIM: [u8; 4] = [0, 80, 120, 160];
const OPACITY: [u8; 4] = [100, 90, 75, 50];
const ZOOM: [u8; 4] = [2, 5, 10, 20];
const MIDDLE: [PinMiddleClick; 3] = [PinMiddleClick::Reset, PinMiddleClick::Close, PinMiddleClick::Nothing];
const KEY_MS: [u32; 4] = [1000, 1400, 2000, 3000];
const KEY_MAX: [u8; 3] = [3, 5, 8];

/// 本页的分段行，`RowId::TunePick` 用下标指回这里。
pub(super) const SEG_ROWS: [RowId; 7] = [
    RowId::TuneBorder,
    RowId::TuneDim,
    RowId::TuneOpacity,
    RowId::TuneZoom,
    RowId::TuneMiddle,
    RowId::TuneKeyTime,
    RowId::TuneKeyMax,
];

/// 分段行的候选文案；不是本页的行返回 `None`。
pub(super) fn options(id: RowId) -> Option<&'static [&'static str]> {
    Some(match id {
        RowId::TuneBorder => &["1", "2", "3", "4"],
        RowId::TuneDim => &["不压暗", "浅", "中", "深"],
        RowId::TuneOpacity => &["100%", "90%", "75%", "50%"],
        RowId::TuneZoom => &["2%", "5%", "10%", "20%"],
        RowId::TuneMiddle => &["还原大小", "关闭贴图", "无"],
        RowId::TuneKeyTime => &["1 秒", "1.4 秒", "2 秒", "3 秒"],
        RowId::TuneKeyMax => &["3 个", "5 个", "8 个"],
        _ => return None,
    })
}

fn nearest<T: Copy + Into<u32>>(all: &[T], value: T) -> usize {
    let value: u32 = value.into();
    (0..all.len())
        .min_by_key(|i| all[*i].into().abs_diff(value))
        .unwrap_or(0)
}

/// 当前选中的是第几项（手改配置写了表外的值时取最接近的一项）。
pub(super) fn current(panel: &Panel, id: RowId) -> usize {
    let t = &panel.config.tuning;
    match id {
        RowId::TuneBorder => nearest(&BORDER, t.shot.border),
        RowId::TuneDim => nearest(&DIM, t.shot.dim),
        RowId::TuneOpacity => nearest(&OPACITY, t.pin.opacity),
        RowId::TuneZoom => nearest(&ZOOM, t.pin.zoom_step),
        RowId::TuneMiddle => MIDDLE.iter().position(|m| *m == t.pin.middle_click).unwrap_or(0),
        RowId::TuneKeyTime => nearest(&KEY_MS, t.keys.show_ms),
        RowId::TuneKeyMax => nearest(&KEY_MAX, t.keys.max),
        _ => 0,
    }
}

/// 录屏音量调节步长（百分比）。
pub(super) const GAIN_STEP_PCT: i32 = 10;

/// 开关行的状态；不是本页的开关返回 `None`。
pub(super) fn toggle_state(panel: &Panel, id: RowId) -> Option<bool> {
    let t = &panel.config.tuning;
    Some(match id {
        RowId::TuneGuides => t.shot.guides,
        RowId::TuneCursor => t.shot.cursor,
        RowId::TuneDisableWheel => t.shot.disable_wheel_tool_switch,
        RowId::CopyLogicalScale => panel.config.copy_logical_scale,
        RowId::LongshotTrimMargin => panel.config.longshot_trim_margin,
        RowId::TuneShadow => t.pin.shadow,
        RowId::TunePinEscConfirm => t.pin.esc_confirm,
        RowId::PinAllDesktops => panel.config.pin_all_desktops,
        RowId::PinShakeHideOthers => panel.config.pin_shake_hide_others,
        RowId::TuneSmoothCursor => t.smooth_cursor,
        RowId::RecordExitAfterEncode => panel.config.record_exit_after_encode,
        RowId::TuneKeepLayout => t.ocr_keep_layout,
        RowId::TuneGlobalMouse => t.global_mouse,
        _ => return None,
    })
}

/// 读取录屏音量增益（`0.0..=2.0`）；非音量步进行返回 `None`。
pub(super) fn gain_of(panel: &Panel, id: RowId) -> Option<f32> {
    match id {
        RowId::RecordSysGain => Some(crate::settings::clamp_record_gain(panel.config.record_sys_gain)),
        RowId::RecordMicGain => Some(crate::settings::clamp_record_gain(panel.config.record_mic_gain)),
        _ => None,
    }
}

/// 将录屏增益换算为整数百分比（`0..=200`）。
pub(super) fn gain_percent(gain: f32) -> i32 {
    (crate::settings::clamp_record_gain(gain) * 100.0).round() as i32
}

/// 格式化录屏音量读数（如 `"100%"`）。
pub(super) fn gain_label(gain: f32) -> String {
    format!("{}%", gain_percent(gain))
}

/// 按百分比步长调节录屏音量（经 `clamp_record_gain` 钳制到 `0%..=200%`）。
pub(super) fn step_gain(panel: &mut Panel, id: RowId, delta_pct: i32) -> bool {
    let slot = match id {
        RowId::RecordSysGain => &mut panel.config.record_sys_gain,
        RowId::RecordMicGain => &mut panel.config.record_mic_gain,
        _ => return false,
    };
    let cur = gain_percent(*slot);
    let next_pct = (cur + delta_pct).clamp(0, 200);
    let next = crate::settings::clamp_record_gain(next_pct as f32 / 100.0);
    if (next - *slot).abs() > f32::EPSILON {
        *slot = next;
        panel.config_dirty = true;
    }
    true
}

/// 键盘 `Space` / `Enter` 激活音量步进：非 100% 还原 100%，已为 100% 切至静音 0%。
pub(super) fn toggle_gain_reset(panel: &mut Panel, id: RowId) -> bool {
    let slot = match id {
        RowId::RecordSysGain => &mut panel.config.record_sys_gain,
        RowId::RecordMicGain => &mut panel.config.record_mic_gain,
        _ => return false,
    };
    let next_pct = if gain_percent(*slot) == 100 { 0 } else { 100 };
    *slot = crate::settings::clamp_record_gain(next_pct as f32 / 100.0);
    panel.config_dirty = true;
    true
}

/// 点击写回。`pick` 是分段行里点中的第几项，开关行传 `None`。返回是否是本页的行。
pub(super) fn apply(panel: &mut Panel, id: RowId, pick: Option<usize>) -> bool {
    let i = pick.unwrap_or(0);
    match id {
        RowId::CopyLogicalScale => panel.config.copy_logical_scale = !panel.config.copy_logical_scale,
        RowId::LongshotTrimMargin => panel.config.longshot_trim_margin = !panel.config.longshot_trim_margin,
        RowId::PinAllDesktops => {
            panel.config.pin_all_desktops = !panel.config.pin_all_desktops;
            crate::pin::sync_desktop_scope(panel.config.pin_all_desktops);
        }
        RowId::PinShakeHideOthers => {
            panel.config.pin_shake_hide_others = !panel.config.pin_shake_hide_others;
            crate::pin::set_shake_hide_others(panel.config.pin_shake_hide_others);
        }
        RowId::RecordExitAfterEncode => panel.config.record_exit_after_encode = !panel.config.record_exit_after_encode,
        _ => {
            let t = &mut panel.config.tuning;
            match id {
                RowId::TuneBorder => t.shot.border = BORDER[i % BORDER.len()],
                RowId::TuneDim => t.shot.dim = DIM[i % DIM.len()],
                RowId::TuneOpacity => t.pin.opacity = OPACITY[i % OPACITY.len()],
                RowId::TuneZoom => t.pin.zoom_step = ZOOM[i % ZOOM.len()],
                RowId::TuneMiddle => t.pin.middle_click = MIDDLE[i % MIDDLE.len()],
                RowId::TuneKeyTime => t.keys.show_ms = KEY_MS[i % KEY_MS.len()],
                RowId::TuneKeyMax => t.keys.max = KEY_MAX[i % KEY_MAX.len()],
                RowId::TuneGuides => t.shot.guides = !t.shot.guides,
                RowId::TuneCursor => t.shot.cursor = !t.shot.cursor,
                RowId::TuneDisableWheel => t.shot.disable_wheel_tool_switch = !t.shot.disable_wheel_tool_switch,
                RowId::TuneShadow => t.pin.shadow = !t.pin.shadow,
                RowId::TunePinEscConfirm => t.pin.esc_confirm = !t.pin.esc_confirm,
                RowId::TuneSmoothCursor => t.smooth_cursor = !t.smooth_cursor,
                RowId::TuneKeepLayout => {
                    t.ocr_keep_layout = !t.ocr_keep_layout;
                    let mode = if t.ocr_keep_layout {
                        crate::settings::tuning::OcrCopyMode::Markdown
                    } else {
                        crate::settings::tuning::OcrCopyMode::Smart
                    };
                    t.ocr_copy_mode = Some(mode);
                    if t.effective_ocr_primary_action().copy_mode().is_some() {
                        t.ocr_primary_action = Some(mode.primary_action());
                    }
                }
                RowId::TuneGlobalMouse => t.global_mouse = !t.global_mouse,
                _ => return false,
            }
        }
    }
    panel.config_dirty = true;
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::panel::controls::Section;

    #[test]
    fn every_row_round_trips_through_the_panel() {
        let mut p = Panel::for_test(Section::Tuning, crate::theme::Theme::Light);
        for id in [
            RowId::TuneBorder,
            RowId::TuneDim,
            RowId::TuneOpacity,
            RowId::TuneZoom,
            RowId::TuneMiddle,
            RowId::TuneKeyTime,
            RowId::TuneKeyMax,
        ] {
            let n = options(id).expect("分段行").len();
            for i in 0..n {
                assert!(apply(&mut p, id, Some(i)));
                assert_eq!(current(&p, id), i, "{id:?} 第 {i} 项");
            }
        }
        assert!(p.config_dirty);
        assert_eq!(p.config.tuning, p.config.tuning.clamped(), "候选值都在合法范围内");
        for id in [
            RowId::TuneGuides,
            RowId::TuneCursor,
            RowId::TuneDisableWheel,
            RowId::CopyLogicalScale,
            RowId::LongshotTrimMargin,
            RowId::TuneShadow,
            RowId::TunePinEscConfirm,
            RowId::PinAllDesktops,
            RowId::PinShakeHideOthers,
            RowId::TuneSmoothCursor,
            RowId::RecordExitAfterEncode,
            RowId::TuneKeepLayout,
            RowId::TuneGlobalMouse,
        ] {
            let before = toggle_state(&p, id).unwrap();
            assert!(apply(&mut p, id, None));
            assert_eq!(toggle_state(&p, id), Some(!before));
        }
        crate::pin::set_all_desktops_default(true);
        crate::pin::set_shake_hide_others(true);
        assert!(!apply(&mut p, RowId::Autostart, None));
        assert_eq!(options(RowId::Autostart), None);
    }

    #[test]
    fn gain_stepper_clamps_bounds_and_formats_percent() {
        let mut p = Panel::for_test(Section::Tuning, crate::theme::Theme::Light);
        assert_eq!(gain_label(p.config.record_sys_gain), "100%");
        assert_eq!(gain_label(p.config.record_mic_gain), "100%");

        // 向上推到上限 200% 且不会越界
        for _ in 0..25 {
            assert!(step_gain(&mut p, RowId::RecordSysGain, GAIN_STEP_PCT));
        }
        assert_eq!(gain_percent(p.config.record_sys_gain), 200);
        assert_eq!(gain_label(p.config.record_sys_gain), "200%");

        // 向下推到下限 0% 且不会变负
        for _ in 0..30 {
            assert!(step_gain(&mut p, RowId::RecordMicGain, -GAIN_STEP_PCT));
        }
        assert_eq!(gain_percent(p.config.record_mic_gain), 0);
        assert_eq!(gain_label(p.config.record_mic_gain), "0%");

        // 非有限与越界值经 clamp_record_gain 收回合法区间
        assert_eq!(gain_percent(f32::NAN), 100);
        assert_eq!(gain_percent(-5.0), 0);
        assert_eq!(gain_percent(9.5), 200);

        // Space/Enter 在非 100% 时还原 100%，在 100% 时切至 0%
        assert!(toggle_gain_reset(&mut p, RowId::RecordMicGain));
        assert_eq!(gain_percent(p.config.record_mic_gain), 100);
        assert!(toggle_gain_reset(&mut p, RowId::RecordMicGain));
        assert_eq!(gain_percent(p.config.record_mic_gain), 0);
        assert!(!step_gain(&mut p, RowId::Autostart, GAIN_STEP_PCT));
    }
}
