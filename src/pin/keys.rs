// SPDX-License-Identifier: GPL-3.0-only
//! 贴图窗口快捷键分类与分发（PixPin 全快捷键兼容 + 主键盘/小键盘数字与加减号混用 + VIP 增强键位）。

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState;
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW, WM_CLOSE};

use super::fx::BRIGHTNESS_STEP;
use super::transform::TransformKind;
use super::window::{ALPHA_STEP, PinWindow};

/// `Esc` 二次确认时间窗口（毫秒）。
pub(super) const ESC_CONFIRM_WINDOW: Duration = Duration::from_millis(1500);

/// `Esc` 二次确认状态机结果。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum EscConfirmOutcome {
    /// 立即关闭贴图（未开启二次确认，或在 1500ms 内按下第二次 Esc）。
    Close,
    /// 首次按下（或上次预确认已超时）：记录时间戳并轻提示。
    Armed,
}

/// 纯函数：推进贴图 `Esc` 二次确认状态机。
pub(super) fn step_esc_confirm(armed_at: &mut Option<Instant>, now: Instant, enabled: bool) -> EscConfirmOutcome {
    if !enabled {
        *armed_at = None;
        return EscConfirmOutcome::Close;
    }
    if let Some(prev) = *armed_at
        && now.saturating_duration_since(prev) <= ESC_CONFIRM_WINDOW
    {
        *armed_at = None;
        return EscConfirmOutcome::Close;
    }
    *armed_at = Some(now);
    EscConfirmOutcome::Armed
}

/// 键盘缩放单步倍率（与滚轮单格 ±10% 对齐）。
const ZOOM_IN_FACTOR: f32 = 1.1;
const ZOOM_OUT_FACTOR: f32 = 1.0 / ZOOM_IN_FACTOR;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum PinKeyAction {
    Edit,
    Retake,
    CopyImage,
    PasteReplace,
    SaveImage,
    QuickSave,
    CopyOcrText,
    InteractiveOcr,
    ToggleOcr,
    CopyTableTsv,
    CopyDocMarkdown,
    DecodeQrBarcode,
    PickColor,
    Transform(TransformKind),
    ToggleGrayscale,
    ToggleInvert,
    Brightness(i32),
    ResetAll,
    ToggleCollapse,
    ToggleTopmost,
    TogglePassthrough,
    ToggleBorder,
    ToggleLock,
    ToggleAnnotations,
    ToggleAnimPause,
    HideSelf,
    HideOthers,
    CycleNextPin,
    CyclePrevPin,
    Alpha(i32),
    ZoomIn { crisp: bool },
    ZoomOut { crisp: bool },
    Close,
    DestroyPermanent,
}

/// 将小键盘数字与加减号归一化到主键盘键码（混用主键盘与小键盘）。
pub(super) fn normalize_vk(vk: u32) -> u32 {
    match vk {
        0x60..=0x69 => vk - 0x60 + 0x30, // VK_NUMPAD0..9 -> '0'..'9'
        0x6B => 0xBB,                    // VK_ADD -> VK_OEM_PLUS ('=')
        0x6D => 0xBD,                    // VK_SUBTRACT -> VK_OEM_MINUS ('-')
        _ => vk,
    }
}

/// 将贴图窗口内的 `WM_KEYDOWN` / `WM_SYSKEYDOWN` 键码与修饰键映射为动作（纯函数，便于单测）。
/// `mods` 位掩码：`ALT = 1`, `CTRL = 2`, `SHIFT = 4`, `WIN = 8`。
pub(super) fn classify_key(vk: u32, mods: u32, first_press: bool) -> Option<PinKeyAction> {
    let key = normalize_vk(vk);
    match (key, mods) {
        (0x1B, 0) if first_press => Some(PinKeyAction::Close),
        (0x1B, 4) if first_press => Some(PinKeyAction::DestroyPermanent),
        (0x57, 2) if first_press => Some(PinKeyAction::Close),
        (0x44, 2) if first_press => Some(PinKeyAction::DestroyPermanent),
        (0x74, 0) if first_press => Some(PinKeyAction::Retake),
        (0x20, 0) if first_press => Some(PinKeyAction::Edit),
        (0x43, 2) if first_press => Some(PinKeyAction::CopyImage),
        (0x56, 2) if first_press => Some(PinKeyAction::PasteReplace),
        (0x53, 2) if first_press => Some(PinKeyAction::SaveImage),
        (0x53, 6) if first_press => Some(PinKeyAction::QuickSave),
        // `Shift+C` 在 `wndproc` 优先直达（含 OCR 激活态），此处保持一致分类不与 `ToggleOcr` 混用
        (0x43, 4) if first_press => Some(PinKeyAction::CopyOcrText),
        (0x4F, 0 | 2) if first_press => Some(PinKeyAction::InteractiveOcr),
        (0x45, 0) if first_press => Some(PinKeyAction::ToggleOcr),
        (0x51, 4) if first_press => Some(PinKeyAction::CopyTableTsv),
        (0x45, 4) if first_press => Some(PinKeyAction::CopyDocMarkdown),
        (0x44, 4) if first_press => Some(PinKeyAction::DecodeQrBarcode),
        (0x43, 1) if first_press => Some(PinKeyAction::PickColor),
        (0x31, 0) if first_press => Some(PinKeyAction::Transform(TransformKind::RotateCw)),
        (0x32, 0) if first_press => Some(PinKeyAction::Transform(TransformKind::RotateCcw)),
        (0x33, 0) if first_press => Some(PinKeyAction::Transform(TransformKind::FlipH)),
        (0x34, 0) if first_press => Some(PinKeyAction::Transform(TransformKind::FlipV)),
        (0x35, 0) if first_press => Some(PinKeyAction::ToggleGrayscale),
        (0x36, 0) if first_press => Some(PinKeyAction::ToggleInvert),
        (0x37, 0) => Some(PinKeyAction::Brightness(BRIGHTNESS_STEP)),
        (0x38, 0) => Some(PinKeyAction::Brightness(-BRIGHTNESS_STEP)),
        (0x30, 0) if first_press => Some(PinKeyAction::ResetAll),
        (0x52 | 0x4D, 0) if first_press => Some(PinKeyAction::ToggleCollapse),
        (0x54, 0) if first_press => Some(PinKeyAction::ToggleTopmost),
        (0x54, 2) if first_press => Some(PinKeyAction::TogglePassthrough),
        (0x59, 0) if first_press => Some(PinKeyAction::ToggleBorder),
        (0x4C, 0) if first_press => Some(PinKeyAction::ToggleLock),
        (0x48, 0) if first_press => Some(PinKeyAction::ToggleAnnotations),
        (0x50, 0) if first_press => Some(PinKeyAction::ToggleAnimPause),
        (0x42, 0) if first_press => Some(PinKeyAction::HideSelf),
        (0x56, 0) if first_press => Some(PinKeyAction::HideOthers),
        (0x09, 0) if first_press => Some(PinKeyAction::CycleNextPin),
        (0x09, 4) if first_press => Some(PinKeyAction::CyclePrevPin),
        (0xDB, 0) => Some(PinKeyAction::Alpha(-ALPHA_STEP)),
        (0xDD, 0) => Some(PinKeyAction::Alpha(ALPHA_STEP)),
        (0xBB, 0 | 4) => Some(PinKeyAction::ZoomIn { crisp: first_press }),
        (0xBD, 0) => Some(PinKeyAction::ZoomOut { crisp: first_press }),
        _ => None,
    }
}

pub(super) fn dispatch_key_action(win: &mut PinWindow, hwnd: HWND, action: PinKeyAction) {
    if action != PinKeyAction::Close {
        win.esc_confirm_at = None;
    }
    match action {
        PinKeyAction::Retake => {
            if let Err(e) = win.retake() {
                win.show_toast(e);
            }
        }
        PinKeyAction::Edit => {
            if !win.is_file_card() {
                super::request_edit(hwnd);
            }
        }
        PinKeyAction::CopyImage => {
            if !win.copy_file_card_path() && !win.copy_full_text_if_card() {
                win.copy_image();
            }
        }
        PinKeyAction::PasteReplace => {
            if !win.is_file_card() {
                win.paste_replace_from_clipboard();
            }
        }
        PinKeyAction::SaveImage => super::request_save(hwnd),
        PinKeyAction::QuickSave => win.quick_save_pin(),
        PinKeyAction::CopyOcrText => {
            if !win.copy_file_card_path() && !win.copy_full_text_if_card() {
                win.copy_all_or_start_ocr();
            }
        }
        PinKeyAction::InteractiveOcr => {
            if !win.is_file_card() {
                win.toggle_interactive_ocr();
            }
        }
        PinKeyAction::ToggleOcr => {
            if !win.is_file_card() {
                win.toggle_ocr();
            }
        }
        PinKeyAction::CopyTableTsv => {
            if !win.is_file_card() {
                win.copy_table_tsv_action();
            }
        }
        PinKeyAction::CopyDocMarkdown => {
            if !win.is_file_card() {
                win.copy_doc_markdown_action();
            }
        }
        PinKeyAction::DecodeQrBarcode => {
            if !win.is_file_card() {
                win.decode_qr_or_barcode_action();
            }
        }
        PinKeyAction::PickColor => win.pick_color_under_cursor(),
        PinKeyAction::Transform(kind) => win.apply_transform(kind),
        PinKeyAction::ToggleGrayscale => win.toggle_grayscale(),
        PinKeyAction::ToggleInvert => win.toggle_invert(),
        PinKeyAction::Brightness(delta) => win.adjust_brightness(delta),
        PinKeyAction::ResetAll => win.reset_all(),
        PinKeyAction::ToggleCollapse => win.toggle_collapse(),
        PinKeyAction::ToggleTopmost => win.toggle_topmost(),
        PinKeyAction::TogglePassthrough => {
            super::passthrough::toggle(hwnd);
        }
        PinKeyAction::ToggleBorder => {
            let _ = unsafe { notify_border_toggled() };
        }
        PinKeyAction::ToggleLock => win.toggle_lock(),
        PinKeyAction::ToggleAnnotations => win.toggle_annotations(),
        PinKeyAction::ToggleAnimPause => win.toggle_anim_pause(),
        PinKeyAction::HideSelf => super::hide_pin(hwnd),
        PinKeyAction::HideOthers => {
            let hidden = super::hide_other_pins(hwnd);
            if hidden > 0 {
                win.show_toast(format!("已隐藏其余 {hidden} 张贴图"));
            }
        }
        PinKeyAction::CycleNextPin => super::cycle_focus(hwnd, false),
        PinKeyAction::CyclePrevPin => super::cycle_focus(hwnd, true),
        PinKeyAction::Alpha(delta) => win.adjust_alpha(delta),
        PinKeyAction::ZoomIn { crisp } => {
            if !win.locked {
                if crisp {
                    win.zoom_step(ZOOM_IN_FACTOR);
                } else {
                    win.rescale_preview(ZOOM_IN_FACTOR);
                }
            }
        }
        PinKeyAction::ZoomOut { crisp } => {
            if !win.locked {
                if crisp {
                    win.zoom_step(ZOOM_OUT_FACTOR);
                } else {
                    win.rescale_preview(ZOOM_OUT_FACTOR);
                }
            }
        }
        PinKeyAction::Close => {
            win.esc_confirm_at = None;
            if win.locked {
                win.show_toast("贴图已锁定，按 L 解锁");
                return;
            }
            let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
        PinKeyAction::DestroyPermanent => {
            win.destroy_without_history = true;
            let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
    }
}

/// 纯 `Esc` 关闭入口：先清除 ROI 裁切框，再检查锁定状态与可选 `esc_confirm` 二次确认。
pub(super) fn dispatch_esc_close(win: &mut PinWindow, hwnd: HWND) {
    if win.roi_crop.is_some() {
        win.esc_confirm_at = None;
        win.clear_roi_crop();
        return;
    }
    if win.locked {
        win.esc_confirm_at = None;
        win.show_toast("贴图已锁定，按 L 解锁");
        return;
    }
    let enabled = crate::settings::tuning::get().pin.esc_confirm;
    match step_esc_confirm(&mut win.esc_confirm_at, Instant::now(), enabled) {
        EscConfirmOutcome::Armed => win.show_toast("再按一次 Esc 关闭贴图"),
        EscConfirmOutcome::Close => {
            let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
    }
}

/// 当前按下的修饰键（MOD_ALT=1 / MOD_CONTROL=2 / MOD_SHIFT=4 / MOD_WIN=8）。
pub(super) fn held_modifiers() -> u32 {
    let mut m = 0u32;
    if unsafe { GetKeyState(0x11) } < 0 {
        m |= 2; // VK_CONTROL
    }
    if unsafe { GetKeyState(0x12) } < 0 {
        m |= 1; // VK_MENU
    }
    if unsafe { GetKeyState(0x10) } < 0 {
        m |= 4; // VK_SHIFT
    }
    if unsafe { GetKeyState(0x5B) } < 0 || unsafe { GetKeyState(0x5C) } < 0 {
        m |= 8; // VK_LWIN / VK_RWIN
    }
    m
}

/// 通知主窗口：贴图边框已在贴图窗口内切换（更新默认配置）。
pub(super) unsafe fn notify_border_toggled() -> windows_core::Result<()> {
    unsafe {
        let Ok(main) = FindWindowW(crate::app::WINDOW_CLASS, None) else {
            return Ok(());
        };
        PostMessageW(Some(main), crate::app::WM_PIN_BORDER_CHANGED, WPARAM(0), LPARAM(0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numpad_keys_normalize_to_main_row_and_oem_plus_minus() {
        for d in 0..=9 {
            assert_eq!(normalize_vk(0x60 + d), 0x30 + d);
            assert_eq!(normalize_vk(0x30 + d), 0x30 + d);
        }
        assert_eq!(normalize_vk(0x6B), 0xBB);
        assert_eq!(normalize_vk(0x6D), 0xBD);
        assert_eq!(normalize_vk(0x52), 0x52);
    }

    #[test]
    fn pixpin_image_processing_shortcuts_work_on_main_and_numpad() {
        assert_eq!(
            classify_key(0x31, 0, true),
            Some(PinKeyAction::Transform(TransformKind::RotateCw))
        );
        assert_eq!(
            classify_key(0x61, 0, true),
            Some(PinKeyAction::Transform(TransformKind::RotateCw))
        );
        assert_eq!(
            classify_key(0x32, 0, true),
            Some(PinKeyAction::Transform(TransformKind::RotateCcw))
        );
        assert_eq!(
            classify_key(0x62, 0, true),
            Some(PinKeyAction::Transform(TransformKind::RotateCcw))
        );
        assert_eq!(
            classify_key(0x33, 0, true),
            Some(PinKeyAction::Transform(TransformKind::FlipH))
        );
        assert_eq!(
            classify_key(0x63, 0, true),
            Some(PinKeyAction::Transform(TransformKind::FlipH))
        );
        assert_eq!(
            classify_key(0x34, 0, true),
            Some(PinKeyAction::Transform(TransformKind::FlipV))
        );
        assert_eq!(
            classify_key(0x64, 0, true),
            Some(PinKeyAction::Transform(TransformKind::FlipV))
        );
        assert_eq!(classify_key(0x35, 0, true), Some(PinKeyAction::ToggleGrayscale));
        assert_eq!(classify_key(0x65, 0, true), Some(PinKeyAction::ToggleGrayscale));
        assert_eq!(classify_key(0x36, 0, true), Some(PinKeyAction::ToggleInvert));
        assert_eq!(classify_key(0x66, 0, true), Some(PinKeyAction::ToggleInvert));
        assert_eq!(
            classify_key(0x37, 0, false),
            Some(PinKeyAction::Brightness(BRIGHTNESS_STEP))
        );
        assert_eq!(
            classify_key(0x67, 0, false),
            Some(PinKeyAction::Brightness(BRIGHTNESS_STEP))
        );
        assert_eq!(
            classify_key(0x38, 0, false),
            Some(PinKeyAction::Brightness(-BRIGHTNESS_STEP))
        );
        assert_eq!(
            classify_key(0x68, 0, false),
            Some(PinKeyAction::Brightness(-BRIGHTNESS_STEP))
        );
        assert_eq!(classify_key(0x30, 0, true), Some(PinKeyAction::ResetAll));
        assert_eq!(classify_key(0x60, 0, true), Some(PinKeyAction::ResetAll));
        // 切换类键忽略自动连发
        assert_eq!(classify_key(0x35, 0, false), None);
        assert_eq!(classify_key(0x30, 0, false), None);
    }

    #[test]
    fn pixpin_window_and_tool_shortcuts_map_accurately() {
        assert_eq!(classify_key(0x52, 0, true), Some(PinKeyAction::ToggleCollapse)); // R
        assert_eq!(classify_key(0x4D, 0, true), Some(PinKeyAction::ToggleCollapse)); // M alias
        assert_eq!(classify_key(0x43, 4, true), Some(PinKeyAction::CopyOcrText)); // Shift+C
        assert_eq!(classify_key(0x4F, 0, true), Some(PinKeyAction::InteractiveOcr)); // O
        assert_eq!(classify_key(0x4F, 2, true), Some(PinKeyAction::InteractiveOcr)); // Ctrl+O
        assert_eq!(classify_key(0x45, 0, true), Some(PinKeyAction::ToggleOcr)); // E
        assert_eq!(classify_key(0x43, 2, true), Some(PinKeyAction::CopyImage)); // Ctrl+C
        assert_eq!(classify_key(0x53, 2, true), Some(PinKeyAction::SaveImage)); // Ctrl+S
        assert_eq!(classify_key(0x57, 2, true), Some(PinKeyAction::Close)); // Ctrl+W
        assert_eq!(classify_key(0x1B, 0, true), Some(PinKeyAction::Close)); // Esc
        assert_eq!(classify_key(0x20, 0, true), Some(PinKeyAction::Edit)); // Space
        assert_eq!(classify_key(0x54, 0, true), Some(PinKeyAction::ToggleTopmost)); // T
        assert_eq!(classify_key(0x54, 2, true), Some(PinKeyAction::TogglePassthrough)); // Ctrl+T
        assert_eq!(classify_key(0x59, 0, true), Some(PinKeyAction::ToggleBorder)); // Y
        assert_eq!(classify_key(0xDB, 0, false), Some(PinKeyAction::Alpha(-ALPHA_STEP))); // [
        assert_eq!(classify_key(0xDD, 0, false), Some(PinKeyAction::Alpha(ALPHA_STEP))); // ]
        assert_eq!(classify_key(0xBB, 0, true), Some(PinKeyAction::ZoomIn { crisp: true })); // =
        assert_eq!(classify_key(0xBB, 4, true), Some(PinKeyAction::ZoomIn { crisp: true })); // Shift+= (+)
        assert_eq!(
            classify_key(0x6B, 0, false),
            Some(PinKeyAction::ZoomIn { crisp: false })
        ); // Numpad +
        assert_eq!(classify_key(0xBD, 0, true), Some(PinKeyAction::ZoomOut { crisp: true })); // -
        assert_eq!(
            classify_key(0x6D, 0, false),
            Some(PinKeyAction::ZoomOut { crisp: false })
        ); // Numpad -
    }

    #[test]
    fn vip_power_suite_shortcuts_map_without_conflicts() {
        assert_eq!(classify_key(0x44, 2, true), Some(PinKeyAction::DestroyPermanent)); // Ctrl+D
        assert_eq!(classify_key(0x1B, 4, true), Some(PinKeyAction::DestroyPermanent)); // Shift+Esc
        assert_eq!(classify_key(0x4C, 0, true), Some(PinKeyAction::ToggleLock)); // L
        assert_eq!(classify_key(0x48, 0, true), Some(PinKeyAction::ToggleAnnotations)); // H
        assert_eq!(classify_key(0x50, 0, true), Some(PinKeyAction::ToggleAnimPause)); // P
        assert_eq!(classify_key(0x42, 0, true), Some(PinKeyAction::HideSelf)); // B
        assert_eq!(classify_key(0x56, 0, true), Some(PinKeyAction::HideOthers)); // V
        assert_eq!(classify_key(0x56, 2, true), Some(PinKeyAction::PasteReplace)); // Ctrl+V
        assert_eq!(classify_key(0x53, 6, true), Some(PinKeyAction::QuickSave)); // Ctrl+Shift+S
        assert_eq!(classify_key(0x09, 0, true), Some(PinKeyAction::CycleNextPin)); // Tab
        assert_eq!(classify_key(0x09, 4, true), Some(PinKeyAction::CyclePrevPin)); // Shift+Tab
        assert_eq!(classify_key(0x51, 4, true), Some(PinKeyAction::CopyTableTsv)); // Shift+Q
        assert_eq!(classify_key(0x45, 4, true), Some(PinKeyAction::CopyDocMarkdown)); // Shift+E
        assert_eq!(classify_key(0x44, 4, true), Some(PinKeyAction::DecodeQrBarcode)); // Shift+D
        assert_eq!(classify_key(0x43, 1, true), Some(PinKeyAction::PickColor)); // Alt+C
        // 连发不重复触发单次开关
        assert_eq!(classify_key(0x4C, 0, false), None);
        assert_eq!(classify_key(0x44, 2, false), None);
        assert_eq!(classify_key(0x1B, 0, false), None);
    }

    #[test]
    fn esc_double_confirm_state_machine_arms_closes_expires_and_respects_disabled() {
        let t0 = Instant::now();
        let mut armed = None;

        // 关闭开关时首次 Esc 直接关闭
        assert_eq!(step_esc_confirm(&mut armed, t0, false), EscConfirmOutcome::Close);
        assert!(armed.is_none());

        // 开启开关时首次 Esc 进入预确认态
        assert_eq!(step_esc_confirm(&mut armed, t0, true), EscConfirmOutcome::Armed);
        assert_eq!(armed, Some(t0));

        // 1500ms 内再次按下 Esc 立即关闭并清空状态
        assert_eq!(
            step_esc_confirm(&mut armed, t0 + Duration::from_millis(800), true),
            EscConfirmOutcome::Close
        );
        assert!(armed.is_none());

        // 恰好 1500ms 边界内仍视为确认关闭
        assert_eq!(step_esc_confirm(&mut armed, t0, true), EscConfirmOutcome::Armed);
        assert_eq!(
            step_esc_confirm(&mut armed, t0 + Duration::from_millis(1500), true),
            EscConfirmOutcome::Close
        );
        assert!(armed.is_none());

        // 超过 1500ms 后再次按下应重新进入预确认态而非直接关闭
        assert_eq!(step_esc_confirm(&mut armed, t0, true), EscConfirmOutcome::Armed);
        let t_expired = t0 + Duration::from_millis(1501);
        assert_eq!(step_esc_confirm(&mut armed, t_expired, true), EscConfirmOutcome::Armed);
        assert_eq!(armed, Some(t_expired));
        assert_eq!(
            step_esc_confirm(&mut armed, t_expired + Duration::from_millis(500), true),
            EscConfirmOutcome::Close
        );
        assert!(armed.is_none());

        // 已有预确认态时若开关被关闭，立即直接关闭并清理状态
        armed = Some(t0);
        assert_eq!(
            step_esc_confirm(&mut armed, t0 + Duration::from_millis(100), false),
            EscConfirmOutcome::Close
        );
        assert!(armed.is_none());
    }
}
