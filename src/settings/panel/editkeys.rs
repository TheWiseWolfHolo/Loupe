// SPDX-License-Identifier: GPL-3.0-only
//! 设置面板文本输入的消息处理：键盘、字符与输入法。
//! 编辑态本身（字符数组 + 光标）与绘制在 `textbox` / `multiline`；这里负责将系统消息翻译为编辑动作。

use std::cell::Cell;

use super::Panel;
use super::textbox::{commit, sync_ime_pos};

thread_local! {
    /// 缓存 `WM_CHAR` 拆成两次投递的 UTF-16 高代理项，确保非 BMP 字符（如扩展汉字与符号）不丢失。
    static HIGH_SURROGATE: Cell<Option<u16>> = const { Cell::new(None) };
}

fn decode_utf16_unit(unit: u16) -> Option<char> {
    if (0xD800..=0xDBFF).contains(&unit) {
        HIGH_SURROGATE.with(|c| c.set(Some(unit)));
        return None;
    }
    if (0xDC00..=0xDFFF).contains(&unit) {
        let hi = HIGH_SURROGATE.with(|c| c.take())?;
        let cp = 0x10000 + (((u32::from(hi) - 0xD800) << 10) | (u32::from(unit) - 0xDC00));
        return char::from_u32(cp);
    }
    HIGH_SURROGATE.with(|c| c.set(None));
    char::from_u32(u32::from(unit))
}

/// 输入框相关消息的总入口（由面板窗口过程先调用）：返回 `true` 表示已消费，
/// 调用方只负责重绘并吞掉消息（不再进热键捕获或默认处理）。
/// 只接管 `WM_KEYDOWN` / `WM_SYSKEYDOWN` / `WM_CHAR` / `WM_IME_*`；其余消息（含 `WM_PAINT`）放行。
pub(super) fn on_message(panel: &mut Panel, msg: u32, wparam: usize, lparam: isize) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{WM_CHAR, WM_IME_COMPOSITION, WM_IME_STARTCOMPOSITION, WM_KEYDOWN};
    if panel.editing.is_none() {
        return false;
    }
    match msg {
        // 仅接管普通按键，放行 WM_SYSKEYDOWN 给 DefWindowProcW（保障 Alt+F4 正常关闭窗口）
        WM_KEYDOWN => {
            on_key_with_mods(panel, wparam as u32, ctrl_down(), shift_down());
            true
        }
        WM_CHAR => {
            if let Some(ch) = decode_utf16_unit(wparam as u16) {
                on_char(panel, ch);
            }
            true
        }
        WM_IME_STARTCOMPOSITION => {
            // 同步候选窗锚点后返回 false，放行给 DefWindowProcW 由系统 IME 正常展示候选窗与组合串
            sync_ime_pos(panel);
            false
        }
        WM_IME_COMPOSITION => on_composition(panel, lparam as u32),
        _ => false,
    }
}

/// Ctrl 是否按下（面板侧判断，与覆盖层 `keys` 同一套 `GetKeyState` 读法）。
fn ctrl_down() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState;
    unsafe { GetKeyState(0x11) as u16 & 0x8000 != 0 }
}

/// Shift 是否按下。
fn shift_down() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState;
    unsafe { GetKeyState(0x10) as u16 & 0x8000 != 0 }
}

/// 键盘处理（支持显式修饰键，便于单测）：返回 `true` 表示已消费。
/// Esc 提交并失焦；单行 Enter 提交失焦，多行 Enter 插入换行；方向键 / Home / End / 退格 / 删除与剪贴板原地处理。
pub(super) fn on_key_with_mods(panel: &mut Panel, vk: u32, ctrl: bool, shift: bool) -> bool {
    let Some((field, multiline)) = panel.editing.as_ref().map(|e| (e.field(), e.is_multiline())) else {
        return false;
    };
    match vk {
        0x1B => {
            commit(panel);
            panel.focused = Some(field);
            return true;
        }
        0x09 if !multiline => {
            commit(panel);
            panel.focused = Some(field);
            panel.focus_step(if shift { -1 } else { 1 });
            return true;
        }
        0x0D => {
            if multiline {
                if let Some(e) = panel.editing.as_mut() {
                    e.insert_newline();
                }
                super::multiline::ensure_caret_visible(panel);
            } else {
                commit(panel);
                panel.focused = Some(field);
                return true;
            }
        }
        0x56 if ctrl => {
            if let Some(text) = crate::output::read_text_from_clipboard()
                && let Some(e) = panel.editing.as_mut()
            {
                e.insert_str(&text);
            }
            if multiline {
                super::multiline::ensure_caret_visible(panel);
            }
        }
        // Ctrl+A 全选，Ctrl+C 复制，Ctrl+X 剪切
        0x41 if ctrl => {
            if let Some(e) = panel.editing.as_mut() {
                e.select_all();
            }
        }
        0x43 | 0x58 if ctrl => {
            if let Some(e) = panel.editing.as_mut()
                && let Some(text) = e.selected_text()
            {
                let copied = crate::output::copy_text_to_clipboard(&text).is_ok();
                // 仅在剪贴板写入成功后才执行剪切删除，防止剪贴板被占用时误丢文字。
                if vk == 0x58 && copied {
                    e.delete_selection();
                }
            }
            if multiline && vk == 0x58 {
                super::multiline::ensure_caret_visible(panel);
            }
        }
        0x26 | 0x28 if multiline => {
            super::multiline::move_vertical(panel, if vk == 0x26 { -1 } else { 1 }, shift);
        }
        0x24 | 0x23 if multiline && !ctrl => {
            super::multiline::move_line_edge(panel, vk == 0x23, shift);
        }
        _ => {
            if let Some(e) = panel.editing.as_mut() {
                match vk {
                    0x08 => e.backspace(),
                    0x2E => e.delete(),
                    0x25 | 0x27 | 0x24 | 0x23 => {
                        e.before_move(shift);
                        match vk {
                            0x25 => e.left(),
                            0x27 => e.right(),
                            0x24 => e.home(),
                            _ => e.end(),
                        }
                    }
                    // 其它键（含修饰键本身）一律吞掉：编辑期间不应触发面板快捷键
                    _ => {}
                }
            }
            if multiline {
                super::multiline::ensure_caret_visible(panel);
            }
        }
    }
    sync_ime_pos(panel);
    true
}

/// 字符输入（`WM_CHAR`）：可打印字符才收；控制字符由 `on_key_with_mods` 处理过了，这里只吞掉。
pub(super) fn on_char(panel: &mut Panel, ch: char) -> bool {
    let Some(multiline) = panel.editing.as_ref().map(|e| e.is_multiline()) else {
        return false;
    };
    if !ch.is_control()
        && let Some(e) = panel.editing.as_mut()
    {
        e.insert_str(&ch.to_string());
    }
    if multiline {
        super::multiline::ensure_caret_visible(panel);
    }
    sync_ime_pos(panel);
    true
}

/// 输入法结果串（`WM_IME_COMPOSITION` + `GCS_RESULTSTR`）：插到光标处。
/// 组合过程串不预览（面板没有自绘候选框，交由输入法自己的候选窗显示）。
fn on_composition(panel: &mut Panel, flags: u32) -> bool {
    use windows::Win32::UI::Input::Ime::{GCS_RESULTSTR, ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext};
    let Some(multiline) = panel.editing.as_ref().map(|e| e.is_multiline()) else {
        return false;
    };
    if flags & GCS_RESULTSTR.0 == 0 {
        // 组合中更新位置并放行给 DefWindowProcW，保证系统拼音候选窗持续跟随且不消失
        sync_ime_pos(panel);
        return false;
    }
    let mut text = String::new();
    unsafe {
        let ctx = ImmGetContext(panel.hwnd);
        if !ctx.0.is_null() {
            let len = ImmGetCompositionStringW(ctx, GCS_RESULTSTR, None, 0);
            if len > 0 {
                let mut buf = vec![0u16; (len / 2) as usize];
                ImmGetCompositionStringW(
                    ctx,
                    GCS_RESULTSTR,
                    Some(buf.as_mut_ptr() as *mut core::ffi::c_void),
                    len as u32,
                );
                text = String::from_utf16_lossy(&buf);
            }
            let _ = ImmReleaseContext(panel.hwnd, ctx);
        }
    }
    if let Some(e) = panel.editing.as_mut() {
        e.insert_str(&text);
    }
    if multiline {
        super::multiline::ensure_caret_visible(panel);
    }
    sync_ime_pos(panel);
    true
}
