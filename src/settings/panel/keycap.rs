// SPDX-License-Identifier: GPL-3.0-only
//! 快捷键行绘制与清空：键帽 + 行内清除按钮、「恢复默认」操作。
//! 从 `draw`/`interact` 拆出，避免单文件超限；模块名沿用「快捷键行」含义。
//!
//! 视觉约定：键帽左对齐、清除按钮右对齐，两者之间留 `CLEAR_GAP`；
//! 已清空的项键帽显示灰色「未设置」，清除按钮同步置灰（避免连点）。

use tiny_skia::Pixmap;

use crate::render::glass::{LensStyle, render_glass_lens};
use crate::render::icon::{self, Icon};
use crate::render::text::FontSpec;

use super::Panel;
use super::controls::{KEY_ROWS, Row, RowId, spec};
use super::draw::draw_spec_centered;

/// 行内命中区域：键帽区与清除按钮区分开，点击行为不同。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Zone {
    /// 行内空白（标签等）：不执行动作。
    Label,
    /// 键帽区：进入捕获态。
    Control,
    /// 清除按钮：直接清空。
    Clear,
}

/// 是否为快捷键行（热键 + 工具切换键，名单见 `controls::KEY_ROWS`）。
/// 这些行共用「点键帽捕获 / 点清除按钮清空」的交互。
pub(super) fn is_key_row(id: RowId) -> bool {
    spec(id).is_some()
}

/// 绘制键帽与清除按钮。`hovered`：鼠标悬停该行时（或该行处于捕获态时）才显现清除按钮，
/// 否则满屏垃圾桶太噪。
pub(super) fn draw(pixmap: &mut Pixmap, panel: &Panel, row: &Row, hovered: bool) {
    let p = panel.palette;
    let s = panel.scale;
    let capturing = panel.capturing == Some(row.id);
    let bound = row_key(panel, row.id) != crate::settings::UNBOUND;
    let c = &row.control;
    let dark = p.bg[0] < 128;
    // 雕塑级液态玻璃键帽：顶缘高光棱线 + 微妙贴地投影 + 捕获态光学蓝呼吸光环
    let kb = *c;
    let rad = (kb.h as f32 * 0.42).min(10.0 * s);
    render_glass_lens(pixmap, kb, rad, dark, s, LensStyle::Keycap { hovered, capturing });

    let text = keycap_text(panel, row.id);
    let font = FontSpec::mono_medium(13.5 * s);
    let color = if capturing {
        p.accent_text
    } else if bound {
        p.text
    } else {
        p.text_dim
    };
    draw_spec_centered(pixmap, kb, &text, &font, color);

    // 清除按钮：悬停该行或该行处于捕获态时以半透明液态玻璃胶囊显现
    if hovered || capturing {
        render_glass_lens(
            pixmap,
            row.clear,
            (row.clear.h as f32 * 0.42).min(9.0 * s),
            dark,
            s,
            LensStyle::Keycap {
                hovered: false,
                capturing: false,
            },
        );
        let icon_color = if bound { p.icon } else { p.icon_dim };
        icon::draw(
            pixmap,
            Icon::Delete,
            row.clear.x as f32 + row.clear.w as f32 / 2.0,
            row.clear.y as f32 + row.clear.h as f32 / 2.0,
            row.clear.w as f32,
            icon_color,
        );
    }
}

/// 该行当前的虚拟键码（未绑定返回 `UNBOUND`）。
fn row_key(panel: &Panel, id: RowId) -> u32 {
    spec(id).map_or(crate::settings::UNBOUND, |s| s.current(&panel.config).0)
}

/// 热键按钮文本。
fn keycap_text(panel: &Panel, id: RowId) -> String {
    if panel.capturing == Some(id) {
        // 两列排布后键帽较窄，捕获提示保持简短
        return "按下新键…".into();
    }
    let Some(key) = spec(id) else { return String::new() };
    let (vk, mods) = key.current(&panel.config);
    super::controls::key_name(vk, mods)
}

impl Panel {
    /// 清空某一行的快捷键：置为 `UNBOUND` 并立即生效。
    /// 已清空的项直接返回（清除按钮此时置灰，连点无副作用）。
    pub(super) fn clear_key(&mut self, id: RowId) {
        self.end_capture();
        let Some(key) = spec(id) else { return };
        if key.current(&self.config).0 == crate::settings::UNBOUND {
            return;
        }
        // 两个全局热键是唯一入口时先说清楚：清空后只能从托盘菜单触发
        if key.confirm_clear {
            let name = key.label;
            let text = format!("清除「{name}」热键后，只能从托盘菜单触发{name}。\n确定清除吗？");
            if !confirm(self.hwnd, &text) {
                return;
            }
        }
        key.apply(&mut self.config, crate::settings::UNBOUND, 0);
        self.config_dirty = true;
    }

    /// 一键恢复默认快捷键（全部键帽行还原，含已清空的项）。
    pub(super) fn reset_keys(&mut self) {
        self.end_capture();
        let text = format!(
            "恢复默认会覆盖当前全部 {} 项快捷键设置（包括已清空的项）。\n确定恢复吗？",
            KEY_ROWS.len()
        );
        if !confirm(self.hwnd, &text) {
            return;
        }
        self.config.hotkey = crate::settings::HotkeyConfig::default();
        self.config.tool_keys = crate::settings::ToolKeys::default();
        self.config_dirty = true;
    }
}

/// `VK_SNAPSHOT` 虚拟键码。
pub(super) const VK_PRINTSCREEN: u32 = 0x2C;

/// 系统截图工具接管 PrintScreen 的提示文案。
pub(super) const PRINTSCREEN_HINT_TEXT: &str =
    "系统「截图工具」已接管 PrintScreen，请在系统设置 > 辅助功能 > 键盘中关闭";

/// 返回第一个绑定了 `VK_SNAPSHOT (0x2C)` 的快捷键行 ID（无则返回 `None`）。
pub(super) fn bound_printscreen_row(cfg: &crate::settings::Config) -> Option<RowId> {
    KEY_ROWS.iter().find_map(|spec| {
        let (vk, _) = spec.current(cfg);
        (vk == VK_PRINTSCREEN).then_some(spec.id)
    })
}

/// 纯函数判定：当任意已绑定快捷键使用 `PrintScreen` 且系统已开启接管时返回 `true`。
pub(super) fn should_show_printscreen_hint(cfg: &crate::settings::Config, system_snipping_enabled: bool) -> bool {
    system_snipping_enabled && bound_printscreen_row(cfg).is_some()
}

/// 读取 `HKCU\Control Panel\Keyboard\PrintScreenKeyForSnippingEnabled == 1`。
pub(super) fn query_printscreen_snipping_enabled() -> bool {
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::core::w;
    let mut value: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    let err = unsafe {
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
    err == ERROR_SUCCESS && size == 4 && value == 1
}

/// 是/否确认框（模态于设置面板）；确认返回 true。
fn confirm(owner: windows::Win32::Foundation::HWND, text: &str) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{IDYES, MB_ICONWARNING, MB_YESNO, MessageBoxW};
    use windows::core::PCWSTR;
    let ws: Vec<u16> = text.encode_utf16().chain([0]).collect();
    let title: Vec<u16> = crate::brand::APP_NAME.encode_utf16().chain([0]).collect();
    unsafe {
        MessageBoxW(
            Some(owner),
            PCWSTR(ws.as_ptr()),
            PCWSTR(title.as_ptr()),
            MB_YESNO | MB_ICONWARNING,
        ) == IDYES
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn printscreen_hint_predicate_requires_both_binding_and_system_flag() {
        let mut cfg = crate::settings::Config::default();
        assert_eq!(bound_printscreen_row(&cfg), None);
        assert!(!should_show_printscreen_hint(&cfg, false));
        assert!(!should_show_printscreen_hint(&cfg, true));

        cfg.hotkey.screenshot_key = VK_PRINTSCREEN;
        assert_eq!(bound_printscreen_row(&cfg), Some(RowId::HotkeyShot));
        assert!(!should_show_printscreen_hint(&cfg, false));
        assert!(should_show_printscreen_hint(&cfg, true));

        cfg.hotkey.screenshot_key = crate::settings::UNBOUND;
        cfg.hotkey.pin_key = VK_PRINTSCREEN;
        assert_eq!(bound_printscreen_row(&cfg), Some(RowId::HotkeyPin));
        assert!(should_show_printscreen_hint(&cfg, true));
    }
}
