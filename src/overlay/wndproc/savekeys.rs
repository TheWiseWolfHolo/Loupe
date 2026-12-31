// SPDX-License-Identifier: GPL-3.0-only
//! 保存 / 快速保存的按键分派：覆盖层内**带修饰键**的组合键。
//!
//! 独立成模块的两个理由：一是 `wndproc` 已接近单文件规模上限；二是这两件事要在
//! `WM_KEYDOWN` 与 `WM_SYSKEYDOWN`（Alt 组合）两条路径上共用同一份判定 ——
//! 分开写迟早一条改了一条没改（`Alt+S` 与 `Ctrl+S` 就会有一边失效）。
//!
//! 判定顺序很关键：**组合键先于无修饰键的覆盖层键**（长截图 `L`、工具键、`F`/`R`），
//! 否则用户若把组合键改到同虚拟键会被无修饰键抢走。

use super::Overlay;
use super::quicksave::combo_match;
use super::{ctrl_down, shift_down, win_down};

/// 处理一次按键。返回 `true` 表示已消费（调用方不再继续分发）。
/// `alt` 由调用方按消息来源给出：`WM_KEYDOWN` 恒 `false`，`WM_SYSKEYDOWN` 取 lparam bit 29。
pub(super) fn handle(overlay: &mut Overlay, vk: u32, alt: bool) -> bool {
    // 既有贴图重编辑模式：选区锁定且结果写回原贴图，保存组合键不适用；
    // 长截图独立标注模式开放保存 / 快速保存。
    if !overlay.can_export_outputs() {
        return false;
    }
    let (c, sh, w) = (ctrl_down(), shift_down(), win_down());
    if combo_match(overlay.quick.key, overlay.quick.modifiers, vk, c, sh, alt, w) {
        overlay.on_quick_save();
        return true;
    }
    if combo_match(overlay.quick.save_key, overlay.quick.save_modifiers, vk, c, sh, alt, w) {
        overlay.on_save();
        return true;
    }
    if combo_match(overlay.pin_key, overlay.pin_modifiers, vk, c, sh, alt, w) {
        overlay.on_pin();
        return true;
    }
    false
}
