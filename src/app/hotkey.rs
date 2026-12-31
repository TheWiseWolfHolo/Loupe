// SPDX-License-Identifier: GPL-3.0-only
//! 全局热键：注册、冲突提示、无修饰键风险首次提示；窗口内方向键步进。

use std::sync::atomic::Ordering;

use windows::Win32::Foundation::{ERROR_HOTKEY_ALREADY_REGISTERED, ERROR_SUCCESS};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey, UnregisterHotKey,
};
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONINFORMATION, MB_ICONWARNING, MB_OK};
use windows::core::{HRESULT, w};

/// `VK_SNAPSHOT`（PrintScreen 虚拟键码）。
pub const VK_PRINTSCREEN: u32 = 0x2C;

/// 检查 Windows「使用 PrintScreen 键打开截图工具」是否接管了 PrintScreen。
/// 读取 `HKCU\Control Panel\Keyboard\PrintScreenKeyForSnippingEnabled`（`REG_DWORD == 1`）；
/// 注册表键不存在或无法读取时安全返回 `false`。
pub fn printscreen_taken_by_snipping_tool() -> bool {
    let mut value: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Control Panel\\Keyboard"),
            w!("PrintScreenKeyForSnippingEnabled"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut core::ffi::c_void),
            Some(&mut size),
        )
    };
    status == ERROR_SUCCESS && value == 1
}

/// 系统截图工具接管 PrintScreen 键时的诊断提示文案。
pub fn printscreen_takeover_hint() -> &'static str {
    "系统「截图工具」已接管 PrintScreen 键，请在 Windows 设置 > 辅助功能 > 键盘 中关闭"
}

/// 拼装单个全局热键注册失败的诊断文本；若绑定 PrintScreen 且检测到系统接管则附带关闭指引。
pub(crate) fn format_hotkey_error(
    name: &str,
    key: u32,
    modifiers: u32,
    reason: &str,
    printscreen_taken: bool,
) -> String {
    let base = format!("{name}（{}） · {reason}", key_name(key, modifiers));
    if key == VK_PRINTSCREEN && printscreen_taken {
        format!("{base}\n  {}", printscreen_takeover_hint())
    } else {
        base
    }
}

/// 绑定裸 PrintScreen 且系统截图工具接管已开启时，即使 `RegisterHotKey` 未报错也返回冲突提示。
pub(crate) fn printscreen_takeover_warning(
    name: &str,
    key: u32,
    modifiers: u32,
    printscreen_taken: bool,
) -> Option<String> {
    if key == VK_PRINTSCREEN && modifiers == 0 && printscreen_taken {
        Some(format!(
            "{name}（{}） · {}",
            key_name(key, modifiers),
            printscreen_takeover_hint()
        ))
    } else {
        None
    }
}

use crate::settings::HotkeyConfig;
use crate::settings::hotkey::key_name;

use super::{
    App, ID_HOTKEY_CUSTOM_SHOT, ID_HOTKEY_EXPLORER_PIN, ID_HOTKEY_LIVE_PIN, ID_HOTKEY_PIN, ID_HOTKEY_RECORD,
    ID_HOTKEY_RESTORE_PIN, ID_HOTKEY_SHOT, ID_HOTKEY_STEPS, ID_HOTKEY_TOGGLE_PINS, ID_HOTKEY_TOPMOST_TOGGLE,
    OVERLAY_RUNNING, message_box, mouse,
};

pub(super) fn global_hotkeys(hk: &HotkeyConfig) -> [(i32, &'static str, u32, u32); 10] {
    [
        (ID_HOTKEY_SHOT, "截图", hk.screenshot_key, hk.screenshot_modifiers),
        (ID_HOTKEY_PIN, "贴图", hk.pin_key, hk.pin_modifiers),
        (
            ID_HOTKEY_TOGGLE_PINS,
            "显示/隐藏贴图",
            hk.toggle_pins_key,
            hk.toggle_pins_modifiers,
        ),
        (ID_HOTKEY_RECORD, "录屏", hk.record_key, hk.record_modifiers),
        (
            ID_HOTKEY_RESTORE_PIN,
            "恢复贴图",
            hk.restore_pin_key,
            hk.restore_pin_modifiers,
        ),
        (
            ID_HOTKEY_CUSTOM_SHOT,
            "自定义截图",
            hk.custom_shot_key,
            hk.custom_shot_modifiers,
        ),
        (
            ID_HOTKEY_LIVE_PIN,
            "窗口实时贴图",
            hk.live_pin_key,
            hk.live_pin_modifiers,
        ),
        (
            ID_HOTKEY_TOPMOST_TOGGLE,
            "窗口置顶",
            hk.topmost_key,
            hk.topmost_modifiers,
        ),
        (ID_HOTKEY_STEPS, "步骤记录", hk.steps_key, hk.steps_modifiers),
        (
            ID_HOTKEY_EXPLORER_PIN,
            "资源管理器贴图",
            hk.explorer_pin_key,
            hk.explorer_pin_modifiers,
        ),
    ]
}

impl App {
    /// 注销旧键后统一注册，一次报告所有失败项。
    /// 同一批冲突只提示一次：别的程序长期占着某个键时，不必每次启动都弹窗。
    pub fn register_hotkeys(&mut self) {
        let bindings = global_hotkeys(&self.config.hotkey);
        for (id, ..) in bindings {
            let _ = unsafe { UnregisterHotKey(Some(self.hwnd), id) };
        }
        let overlay_running = OVERLAY_RUNNING.load(Ordering::Acquire);
        let errors = bindings
            .into_iter()
            .filter(|(id, ..)| *id != ID_HOTKEY_PIN || !overlay_running)
            .filter_map(|(id, name, key, mods)| self.register_one(id, name, key, mods))
            .collect::<Vec<_>>();
        if errors == self.config.hotkey_conflicts_seen {
            return;
        }
        self.config.hotkey_conflicts_seen = errors.clone();
        self.config.save();
        if !errors.is_empty() {
            let text = format!("无法注册以下热键。请在设置中更换。\n\n{}", errors.join("\n"));
            message_box(Some(self.hwnd), &text, MB_OK | MB_ICONWARNING);
        }
    }

    /// 覆盖层退出时只恢复让给覆盖层的贴图热键。
    pub(super) fn restore_pin_hotkey(&self) {
        if OVERLAY_RUNNING.load(Ordering::Acquire) {
            return;
        }
        let hk = &self.config.hotkey;
        let _ = unsafe { UnregisterHotKey(Some(self.hwnd), ID_HOTKEY_PIN) };
        if let Some(error) = self.register_one(ID_HOTKEY_PIN, "贴图", hk.pin_key, hk.pin_modifiers) {
            let text = format!("无法注册热键 {error}\n请在设置中更换。");
            message_box(Some(self.hwnd), &text, MB_OK | MB_ICONWARNING);
        }
    }

    fn register_one(&self, id: i32, name: &str, key: u32, modifiers: u32) -> Option<String> {
        // 未绑定的键跳过，鼠标键由 Raw Input 分发。
        if key == crate::settings::UNBOUND || mouse::is_mouse_key(key) {
            return None;
        }
        let taken = key == VK_PRINTSCREEN && printscreen_taken_by_snipping_tool();
        match unsafe { RegisterHotKey(Some(self.hwnd), id, mod_flags(modifiers), key) } {
            Ok(()) => printscreen_takeover_warning(name, key, modifiers, taken),
            Err(error) => {
                let reason = if error.code() == HRESULT::from_win32(ERROR_HOTKEY_ALREADY_REGISTERED.0) {
                    "该组合键已被占用".to_owned()
                } else {
                    error.to_string()
                };
                Some(format_hotkey_error(name, key, modifiers, &reason, taken))
            }
        }
    }

    /// 无修饰键的全局热键会抢占其他程序的按键，仅首次启动提示一次。
    /// 已被清空的键不参与（否则把两个全局热键都关掉时还会提示没修饰键）。
    pub fn maybe_warn_no_modifier_clash(&mut self) {
        let hk = &self.config.hotkey;
        if !self.config.hotkey_warned
            && hk.screenshot_key != crate::settings::UNBOUND
            && hk.pin_key != crate::settings::UNBOUND
            && hk.screenshot_modifiers == 0
            && hk.pin_modifiers == 0
            // 鼠标键不抢占其他程序的键盘：两个都是鼠标键就不必警告
            && !(mouse::is_mouse_key(hk.screenshot_key) && mouse::is_mouse_key(hk.pin_key))
        {
            let shot = crate::settings::hotkey::key_name(hk.screenshot_key, hk.screenshot_modifiers);
            let pin = crate::settings::hotkey::key_name(hk.pin_key, hk.pin_modifiers);
            let msg = format!(
                "截图({shot})与贴图({pin})热键未使用修饰键，会覆盖其他程序的按键。\n如影响其他软件使用，请在设置中更换热键。"
            );
            self.config.hotkey_warned = true;
            self.config.save();
            message_box(Some(self.hwnd), &msg, MB_OK | MB_ICONINFORMATION);
        }
    }

    /// 全局热键分发。
    pub fn handle_hotkey(&mut self, id: i32) {
        if super::game_guard::should_suppress_hotkey(
            self.config.fullscreen_pause_hotkeys,
            &self.config.ignored_processes,
        ) {
            return;
        }
        match id {
            ID_HOTKEY_SHOT => self.start_capture(),
            // 非截图状态按贴图热键（默认 Ctrl+2）-> 剪贴板图片/文件/色卡/文本贴到屏幕
            ID_HOTKEY_PIN => {
                match crate::pin::from_clipboard(self.hinstance, self.config.pin_position, self.config.pin_border) {
                    crate::pin::ClipboardPinResult::Pinned => self.arm_ocr_idle_timer(),
                    crate::pin::ClipboardPinResult::Empty => {
                        let palette = crate::theme::palette(crate::theme::resolve(self.config.theme));
                        super::cloud_pill::show_notice(
                            self.hwnd,
                            "剪贴板暂无可贴图内容",
                            super::cloud_pill::NoticeTone::Neutral,
                            1_800,
                            palette,
                        );
                    }
                    crate::pin::ClipboardPinResult::Debounced | crate::pin::ClipboardPinResult::Failed => {}
                }
            }
            ID_HOTKEY_TOGGLE_PINS => {
                crate::pin::toggle_hide_all();
            }
            ID_HOTKEY_RECORD => self.start_record(),
            ID_HOTKEY_RESTORE_PIN => {
                if crate::pin::restore_last(self.hinstance, self.config.pin_border) {
                    self.arm_ocr_idle_timer();
                }
            }
            ID_HOTKEY_CUSTOM_SHOT => self.open_custom_shot(),
            ID_HOTKEY_LIVE_PIN => self.pin_active_window(),
            ID_HOTKEY_TOPMOST_TOGGLE => self.toggle_foreground_topmost(),
            ID_HOTKEY_STEPS => self.start_steps(),
            ID_HOTKEY_EXPLORER_PIN => self.pin_explorer_selection(),
            _ => {}
        }
    }
}

/// 方向键微调步进：1px，按住 Shift 5px。
/// 覆盖层（移动选中对象 / 选区框）与贴图窗口（移动窗口）共用。
pub(crate) fn arrow_step(vk: u32, shift: bool) -> Option<(i32, i32)> {
    let s = if shift { 5 } else { 1 };
    match vk {
        0x25 => Some((-s, 0)), // VK_LEFT
        0x26 => Some((0, -s)), // VK_UP
        0x27 => Some((s, 0)),  // VK_RIGHT
        0x28 => Some((0, s)),  // VK_DOWN
        _ => None,
    }
}

/// 组装热键修饰键位标志。
pub(crate) fn mod_flags(modifiers: u32) -> HOT_KEY_MODIFIERS {
    let mut m = HOT_KEY_MODIFIERS(0);
    if modifiers & MOD_ALT.0 != 0 {
        m |= MOD_ALT;
    }
    if modifiers & MOD_CONTROL.0 != 0 {
        m |= MOD_CONTROL;
    }
    if modifiers & MOD_SHIFT.0 != 0 {
        m |= MOD_SHIFT;
    }
    if modifiers & MOD_WIN.0 != 0 {
        m |= MOD_WIN;
    }
    m |= MOD_NOREPEAT;
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 配置里的修饰位（`settings::MOD_*_BIT`）与 Win32 `MOD_*` 同值：映射后应一一对应，
    /// 且一律带 `MOD_NOREPEAT`（按住不连发）。再次截图键走同一套映射。
    #[test]
    fn mod_flags_map_config_bits() {
        use crate::settings::hotkey::{MOD_ALT_BIT, MOD_CTRL_BIT, MOD_SHIFT_BIT, MOD_WIN_BIT};
        let shift = mod_flags(MOD_SHIFT_BIT);
        assert_eq!(shift & MOD_SHIFT, MOD_SHIFT);
        assert_eq!(shift & MOD_CONTROL, HOT_KEY_MODIFIERS(0));
        assert_eq!(shift & MOD_NOREPEAT, MOD_NOREPEAT, "应带 MOD_NOREPEAT");
        let all = mod_flags(MOD_ALT_BIT | MOD_CTRL_BIT | MOD_SHIFT_BIT | MOD_WIN_BIT);
        for m in [MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN, MOD_NOREPEAT] {
            assert_eq!(all & m, m, "{m:?} 未被映射");
        }
        assert_eq!(mod_flags(0) & MOD_NOREPEAT, MOD_NOREPEAT, "无修饰键也应带 NOREPEAT");
    }

    #[test]
    fn arrow_step_uses_one_pixel_or_five_with_shift() {
        assert_eq!(arrow_step(0x25, false), Some((-1, 0)));
        assert_eq!(arrow_step(0x26, false), Some((0, -1)));
        assert_eq!(arrow_step(0x27, false), Some((1, 0)));
        assert_eq!(arrow_step(0x28, false), Some((0, 1)));
        assert_eq!(arrow_step(0x25, true), Some((-5, 0)));
        assert_eq!(arrow_step(0x28, true), Some((0, 5)));
        assert_eq!(arrow_step(0x41, false), None, "非方向键不产生步进");
    }

    #[test]
    fn global_hotkey_ids_are_unique() {
        let ids = global_hotkeys(&HotkeyConfig::default()).map(|(id, ..)| id);
        let mut sorted = ids.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), ids.len(), "全局热键 ID 不应重复：{ids:?}");
    }

    #[test]
    fn printscreen_takeover_hint_and_diagnostics() {
        let hint = printscreen_takeover_hint();
        assert_eq!(
            hint,
            "系统「截图工具」已接管 PrintScreen 键，请在 Windows 设置 > 辅助功能 > 键盘 中关闭"
        );
        assert!(!hint.contains('\u{2014}'), "提示文案不应含破折号");

        // 注册表探测不得 panic（无论当前机器是否开启系统接管）
        let _ = printscreen_taken_by_snipping_tool();

        // 绑定 VK_SNAPSHOT 且检测到接管时，失败诊断附带提示
        let err_taken = format_hotkey_error("截图", VK_PRINTSCREEN, 0, "该组合键已被占用", true);
        assert!(err_taken.contains(hint), "应附带截图工具接管提示：{err_taken}");

        // 未接管或其他键不附带提示
        let err_plain = format_hotkey_error("截图", VK_PRINTSCREEN, 0, "该组合键已被占用", false);
        assert!(!err_plain.contains(hint), "{err_plain}");
        let err_other = format_hotkey_error("截图", 0x70, 0, "该组合键已被占用", true);
        assert!(!err_other.contains(hint), "{err_other}");

        // 裸 PrintScreen 即使注册成功，若检测到接管也给出提醒；带修饰键或非 PrintScreen 不误报
        assert!(printscreen_takeover_warning("截图", VK_PRINTSCREEN, 0, true).is_some_and(|m| m.contains(hint)));
        assert!(printscreen_takeover_warning("截图", VK_PRINTSCREEN, 0, false).is_none());
        assert!(printscreen_takeover_warning("截图", VK_PRINTSCREEN, 2, true).is_none());
        assert!(printscreen_takeover_warning("截图", 0x70, 0, true).is_none());
    }
}
