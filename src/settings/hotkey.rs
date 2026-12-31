// SPDX-License-Identifier: GPL-3.0-only
//! 快捷键配置：每项独立虚拟键码 + 修饰键位标志。
//! 从 `settings::mod` 拆出（原文件已接近单文件规模上限）；`mod.rs` 原样转出，
//! 外部引用 `crate::settings::HotkeyConfig` 等无需改动。

use serde::{Deserialize, Serialize};
use windows::Win32::UI::Input::KeyboardAndMouse::{MAPVK_VK_TO_CHAR, MapVirtualKeyW};

/// 未绑定语义：虚拟键码为 0 表示「该项不绑定任何键」。
/// 旧配置里不存在 0 值，只在用户显式清空时出现，回退默认逻辑不受影响。
pub const UNBOUND: u32 = 0;

/// 热键配置：每键独立虚拟键码 + 修饰键位标志（0 = 无修饰键，需提示风险）。
/// 截图与贴图各自持有修饰键，互不影响（修复历史共享缺陷）。
/// 虚拟键码 `UNBOUND`（0）表示该项被用户清空，注册层跳过、显示为「未设置」。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct HotkeyConfig {
    /// 截图热键虚拟键码（默认 Ctrl+1：1 = 0x31）
    pub screenshot_key: u32,
    /// 截图热键修饰键位标志（MOD_ALT | MOD_CONTROL | MOD_SHIFT | MOD_WIN，默认 `MOD_CTRL_BIT`）
    pub screenshot_modifiers: u32,
    /// 贴图热键虚拟键码（默认 Ctrl+2：2 = 0x32）
    pub pin_key: u32,
    /// 贴图热键修饰键位标志（默认 `MOD_CTRL_BIT`）
    pub pin_modifiers: u32,
    pub toggle_pins_key: u32,
    pub toggle_pins_modifiers: u32,
    pub record_key: u32,
    pub record_modifiers: u32,
    pub restore_pin_key: u32,
    pub restore_pin_modifiers: u32,
    pub custom_shot_key: u32,
    pub custom_shot_modifiers: u32,
    pub live_pin_key: u32,
    pub live_pin_modifiers: u32,
    pub topmost_key: u32,
    pub topmost_modifiers: u32,
    pub steps_key: u32,
    pub steps_modifiers: u32,
    /// 资源管理器选中项直贴全局热键（默认 `Alt+\``：0xC0 + `MOD_ALT_BIT`）。
    pub explorer_pin_key: u32,
    pub explorer_pin_modifiers: u32,
    /// 再次截图键（默认 Ctrl+Shift+1 = 0x31 + Ctrl+Shift）：**只在截图覆盖层内生效**，
    /// 把当前画面（含工具栏 / 选区 / 标注）当作新底图重新框选，用于截取本软件自己的界面。
    /// 由覆盖层线程临时注册（`overlay::recapture`），覆盖层关闭即失效；`UNBOUND` = 未启用。
    pub recapture_key: u32,
    /// 再次截图键修饰键位标志
    pub recapture_modifiers: u32,
    /// 贴图边框/阴影开关热键（默认 Y = 0x59，无修饰键；`UNBOUND` = 未启用）
    pub border_key: u32,
    /// 贴图边框开关热键修饰键位标志
    pub border_modifiers: u32,
    /// 长截图键虚拟键码（截图覆盖层内按下，默认 L = 0x4C；无修饰键，与工具切换键同组，
    /// 让出 S 给 W/A/S/D 1px 光标微调；`UNBOUND` = 未启用）
    pub longshot_key: u32,
    /// 保存（另存为对话框）键（默认 Ctrl+S）：覆盖层内按下，弹原生另存为对话框。
    /// 此前硬编码在 `overlay::wndproc`，0.13 起与其它键一同可配。
    pub save_key: u32,
    /// 保存键修饰键位标志（默认 `MOD_CTRL_BIT`）。
    pub save_modifiers: u32,
    /// 快速保存键（默认 Ctrl+Shift+S）：按模板路径直接落盘，不弹对话框。
    pub quick_save_key: u32,
    /// 快速保存键修饰键位标志（默认 `MOD_CTRL_BIT | MOD_SHIFT_BIT`）。
    pub quick_save_modifiers: u32,
    /// 全屏键（覆盖层内按下，默认 F = 0x46；无修饰键）：把光标所在显示器的
    /// 整屏（含任务栏）作为选区，且只在当前没有选区时生效；`UNBOUND` = 未启用。
    pub fullscreen_key: u32,
    /// 上次区域键（覆盖层内按下，默认 R = 0x52；无修饰键）：复用本次运行里
    /// 上次框选 / 窗口吸附确定的区域，同样只在没有选区时生效；`UNBOUND` = 未启用。
    pub last_area_key: u32,
    /// 遗留字段（旧版本两键共享修饰键，TOML 键名仍为 `modifiers`）：仅加载迁移用，不再写入。
    #[serde(default, skip_serializing, rename = "modifiers")]
    pub legacy_modifiers: u32,
}

impl Default for HotkeyConfig {
    fn default() -> Self {
        Self {
            screenshot_key: 0x31,               // Ctrl+1
            screenshot_modifiers: MOD_CTRL_BIT, // Ctrl
            pin_key: 0x32,                      // Ctrl+2
            pin_modifiers: MOD_CTRL_BIT,        // Ctrl
            toggle_pins_key: 0x32,
            toggle_pins_modifiers: MOD_CTRL_BIT | MOD_SHIFT_BIT,
            record_key: 0x52,
            record_modifiers: MOD_CTRL_BIT | MOD_ALT_BIT,
            restore_pin_key: 0x33,
            restore_pin_modifiers: MOD_CTRL_BIT,
            custom_shot_key: 0x31,
            custom_shot_modifiers: MOD_ALT_BIT,
            live_pin_key: 0x57,
            live_pin_modifiers: MOD_ALT_BIT,
            topmost_key: 0x54,
            topmost_modifiers: MOD_CTRL_BIT | MOD_ALT_BIT,
            steps_key: UNBOUND,
            steps_modifiers: 0,
            explorer_pin_key: 0xC0, // Alt+`
            explorer_pin_modifiers: MOD_ALT_BIT,
            recapture_key: 0x31,                                // Ctrl+Shift+1
            recapture_modifiers: MOD_CTRL_BIT | MOD_SHIFT_BIT,  // Ctrl+Shift
            border_key: 0x59,                                   // Y
            border_modifiers: 0,                                // 无修饰键
            longshot_key: 0x4C,                                 // L
            save_key: 0x53,                                     // Ctrl+S
            save_modifiers: MOD_CTRL_BIT,                       // Ctrl
            quick_save_key: 0x53,                               // Ctrl+Shift+S
            quick_save_modifiers: MOD_CTRL_BIT | MOD_SHIFT_BIT, // Ctrl+Shift
            fullscreen_key: 0x46,                               // F
            last_area_key: 0x52,                                // R
            legacy_modifiers: 0,
        }
    }
}

/// 工具切换键：覆盖层内按数字键切换标注工具，每工具一个虚拟键码；
/// `UNBOUND`（0）= 该项不绑定。
type ToolKey = u32;
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolKeys {
    pub rect: ToolKey,
    pub arrow: ToolKey,
    pub text: ToolKey,
    pub blur: ToolKey,
    pub highlight: ToolKey,
    pub glow: ToolKey,
    /// 序号标记。
    pub number: ToolKey,
    /// 直线。
    pub line: ToolKey,
    /// 椭圆。
    pub ellipse: ToolKey,
    /// 手绘自由笔画。
    pub freehand: ToolKey,
    /// 标注放大镜（默认未绑定，保持现有 1..0 与热键 100% 兼容）。
    pub loupe: ToolKey,
    /// 移动选区（框选完成后的缺省态）：按下即回指针模式。
    pub move_key: ToolKey,
}

/// 修饰键位掩码（与 `HotkeyConfig` 的 `*_modifiers` 一致）。
pub const MOD_ALT_BIT: u32 = 1 << 0;
pub const MOD_CTRL_BIT: u32 = 1 << 1;
pub const MOD_SHIFT_BIT: u32 = 1 << 2;
pub const MOD_WIN_BIT: u32 = 1 << 3;

/// 虚拟键 → 显示名（如 F1、Ctrl+C）。未绑定（0）显示为「未设置」。
/// 定义放在配置模块与键码同源：设置面板键帽与截图控件悬浮提示都要用，
/// 不该让覆盖层反向依赖设置面板的内部布局模块。
pub fn key_name(vk: u32, mods: u32) -> String {
    if vk == UNBOUND {
        return "未设置".into();
    }
    let mut s = String::new();
    if mods & MOD_CTRL_BIT != 0 {
        s += "Ctrl+";
    }
    if mods & MOD_ALT_BIT != 0 {
        s += "Alt+";
    }
    if mods & MOD_SHIFT_BIT != 0 {
        s += "Shift+";
    }
    if mods & MOD_WIN_BIT != 0 {
        s += "Win+";
    }
    s += &vk_name(vk);
    s
}

/// 虚拟键 → 键名。
pub fn vk_name(vk: u32) -> String {
    match vk {
        0x70..=0x87 => format!("F{}", vk - 0x70 + 1),
        0x1B => "Esc".into(),
        0x20 => "Space".into(),
        0x09 => "Tab".into(),
        0x0D => "Enter".into(),
        0x2E => "Del".into(),
        0x08 => "Backspace".into(),
        0x14 => "CapsLock".into(),
        0x23 => "End".into(),
        0x24 => "Home".into(),
        0x21 => "PgUp".into(),
        0x22 => "PgDn".into(),
        0x2D => "Insert".into(),
        0x90 => "NumLock".into(),
        0x91 => "ScrollLock".into(),
        // 少数紧凑键盘把 PrtScn 位置上报为 VK_PAUSE（#67）
        0x13 => "Pause".into(),
        // 鼠标键：沿用 winuser.h 的 VK_MBUTTON / VK_XBUTTON* 编号
        0x04 => "鼠标中键".into(),
        0x05 => "鼠标侧键1".into(),
        0x06 => "鼠标侧键2".into(),
        // PrintScreen：无对应字符，直接给键名（#67）
        0x2C => "PrtScn".into(),
        0x27 => "→".into(),
        0x25 => "←".into(),
        0x26 => "↑".into(),
        0x28 => "↓".into(),
        0xC0 => "`".into(),
        // 常规字符键：MapVirtualKeyW 取键名（组合键 Shift+ 时字符可能大写/符号）
        _ => {
            let ch = unsafe { MapVirtualKeyW(vk, MAPVK_VK_TO_CHAR) } & 0xFFFF;
            if ch != 0 && (ch as u8).is_ascii_graphic() {
                (ch as u8 as char).to_uppercase().to_string()
            } else {
                format!("键 {vk:#x}")
            }
        }
    }
}

impl Default for ToolKeys {
    fn default() -> Self {
        Self {
            rect: 0x31,      // 1
            ellipse: 0x32,   // 2
            line: 0x33,      // 3
            arrow: 0x34,     // 4
            freehand: 0x35,  // 5
            highlight: 0x36, // 6
            blur: 0x37,      // 7
            text: 0x38,      // 8
            number: 0x39,    // 9
            glow: 0x30,      // 0
            loupe: UNBOUND,
            move_key: 0x56, // V
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PixPin 默认全局与覆盖层热键：Ctrl+1 截图 / Ctrl+2 贴图 / Ctrl+Shift+1 再次截图 /
    /// Y 贴图边框 / L 长截图 / Ctrl+S 保存 / Ctrl+Shift+S 快速保存。
    #[test]
    fn pixpin_default_hotkeys() {
        let h = HotkeyConfig::default();
        assert_eq!(key_name(h.screenshot_key, h.screenshot_modifiers), "Ctrl+1");
        assert_eq!(key_name(h.pin_key, h.pin_modifiers), "Ctrl+2");
        assert_eq!(key_name(h.recapture_key, h.recapture_modifiers), "Ctrl+Shift+1");
        assert_eq!(key_name(h.border_key, h.border_modifiers), "Y");
        assert_eq!(key_name(h.longshot_key, 0), "L");
        assert_eq!(key_name(h.save_key, h.save_modifiers), "Ctrl+S");
        assert_eq!(key_name(h.quick_save_key, h.quick_save_modifiers), "Ctrl+Shift+S");
    }

    /// 工具默认键按 PixPin 视觉顺序 1..0 + V 排列，且互不重复。
    #[test]
    fn tool_keys_match_pixpin_order_and_are_unique() {
        let k = ToolKeys::default();
        assert_eq!(k.rect, 0x31, "矩形默认键应为 1");
        assert_eq!(k.ellipse, 0x32, "椭圆默认键应为 2");
        assert_eq!(k.line, 0x33, "直线默认键应为 3");
        assert_eq!(k.arrow, 0x34, "箭头默认键应为 4");
        assert_eq!(k.freehand, 0x35, "手绘默认键应为 5");
        assert_eq!(k.highlight, 0x36, "荧光笔默认键应为 6");
        assert_eq!(k.blur, 0x37, "模糊默认键应为 7");
        assert_eq!(k.text, 0x38, "文本默认键应为 8");
        assert_eq!(k.number, 0x39, "序号默认键应为 9");
        assert_eq!(k.glow, 0x30, "聚光灯默认键应为 0");
        // 与已有工具键互不重复
        let all = [
            k.rect,
            k.ellipse,
            k.line,
            k.arrow,
            k.freehand,
            k.highlight,
            k.blur,
            k.text,
            k.number,
            k.glow,
            k.move_key,
        ];
        let mut uniq = all.to_vec();
        uniq.sort_unstable();
        uniq.dedup();
        assert_eq!(uniq.len(), all.len(), "工具键默认值不应重复：{all:?}");
    }

    /// 移动键默认 V，且不与其他工具键 / 长截图键（L）撞车。
    #[test]
    fn move_key_defaults_to_v() {
        let k = ToolKeys::default();
        assert_eq!(k.move_key, 0x56, "移动键默认应为 V");
        assert_ne!(
            k.move_key,
            HotkeyConfig::default().longshot_key,
            "不应与长截图键（L）重复"
        );
    }

    /// 快速选区键：默认 F / R，与长截图键、工具键互不重复。
    /// 撞车会让「按 F 画全屏」变成「剪成自由笔画」，只能靠单测守。
    #[test]
    fn quick_select_keys_default_to_f_and_r() {
        let h = HotkeyConfig::default();
        let k = ToolKeys::default();
        assert_eq!(h.fullscreen_key, 0x46, "全屏键默认应为 F");
        assert_eq!(h.last_area_key, 0x52, "上次区域键默认应为 R");
        let others = [
            h.longshot_key,
            k.move_key,
            k.rect,
            k.arrow,
            k.text,
            k.blur,
            k.highlight,
            k.glow,
            k.number,
            k.line,
            k.ellipse,
            k.freehand,
        ];
        for vk in [h.fullscreen_key, h.last_area_key] {
            assert!(!others.contains(&vk), "快速选区键 {vk:#x} 与其它按键重复：{others:?}");
        }
        assert_ne!(h.fullscreen_key, h.last_area_key, "两个快速选区键不应相同");
    }

    /// 保存 / 快速保存：同一虚拟键 S、靠修饰键区分（Ctrl+S / Ctrl+Shift+S），
    /// 长截图默认 L 让出裸 S 给 W/A/S/D 光标 1px 微调。
    #[test]
    fn save_keys_share_vk_s_but_differ_by_modifiers() {
        let h = HotkeyConfig::default();
        assert_eq!((h.save_key, h.save_modifiers), (0x53, MOD_CTRL_BIT), "保存默认 Ctrl+S");
        assert_eq!(
            (h.quick_save_key, h.quick_save_modifiers),
            (0x53, MOD_CTRL_BIT | MOD_SHIFT_BIT),
            "快速保存默认 Ctrl+Shift+S"
        );
        assert_ne!(h.save_modifiers, h.quick_save_modifiers, "两个键不能是同一组合");
        assert_eq!(key_name(h.save_key, h.save_modifiers), "Ctrl+S");
        assert_eq!(key_name(h.quick_save_key, h.quick_save_modifiers), "Ctrl+Shift+S");
        assert_eq!(h.longshot_key, 0x4C, "长截图键默认应为 L");
    }
}
