// SPDX-License-Identifier: GPL-3.0-only
//! 设置面板键盘交互：热键捕获、冲突检测、输入法屏蔽、焦点遍历与控件键盘操作。
//! 从 `interact` 拆出，控制单文件规模；鼠标悬停与点击见 `super`。

use windows::Win32::UI::Input::Ime::{HIMC, ImmAssociateContext};
use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState;

use super::super::Panel;
use super::super::controls::{
    Item, KeyBind, MOD_ALT_BIT, MOD_CTRL_BIT, MOD_SHIFT_BIT, MOD_WIN_BIT, Row, RowId, RowKind, conflicts_for, key_name,
    spec,
};
use super::super::keycap::Zone;

/// 某行是否参与键盘 Tab / 方向键焦点遍历（跳过纯分组标题与纯展示只读项）。
pub(in crate::settings::panel) fn is_focusable(row: &Row) -> bool {
    if row.kind == RowKind::Heading {
        return false;
    }
    if matches!(
        row.id,
        RowId::CloudOcrNote | RowId::QuickPreview | RowId::PrintScreenHint
    ) {
        return false;
    }
    true
}

impl Panel {
    /// 当前分类页可获得键盘焦点的控件顺序。
    pub(in crate::settings::panel) fn focusable_rows(&self) -> Vec<RowId> {
        self.layout()
            .items
            .into_iter()
            .filter_map(|it| match it {
                Item::Row(r) if is_focusable(&r) => Some(r.id),
                _ => None,
            })
            .collect()
    }

    /// 按步进方向（`+1` 下一项 / `-1` 上一项）移动键盘焦点，首尾回绕。
    pub(in crate::settings::panel) fn focus_step(&mut self, delta: isize) {
        let rows = self.focusable_rows();
        if rows.is_empty() {
            self.focused = None;
            return;
        }
        let next = match self.focused.and_then(|id| rows.iter().position(|r| *r == id)) {
            Some(idx) => {
                let len = rows.len() as isize;
                ((idx as isize + delta).rem_euclid(len)) as usize
            }
            None => {
                if delta >= 0 {
                    0
                } else {
                    rows.len() - 1
                }
            }
        };
        self.focused = Some(rows[next]);
    }

    /// 窗口过程入口：读取实时 Shift 状态并分发非捕获 / 非编辑态的键盘导航。
    pub(in crate::settings::panel) fn on_nav_key_live(&mut self, vk: u32) -> bool {
        self.on_nav_key(vk, key_down(0x10))
    }

    /// 键盘导航与控件操作（显式传 `shift`，便于无窗口单元测试）：返回 `true` 表示已消费并需重绘。
    pub(in crate::settings::panel) fn on_nav_key(&mut self, vk: u32, shift: bool) -> bool {
        // 下拉列表展开时：Esc 关闭，上下切换候选项，Space/Enter 确认，Tab 关闭并切焦点
        if let Some(select_id) = self.open_select {
            let opts = super::super::savepage::select_options(select_id);
            match vk {
                0x1B => {
                    self.open_select = None;
                    self.select_hover = None;
                    self.focused = Some(select_id);
                    return true;
                }
                0x26 | 0x28 if !opts.is_empty() => {
                    let cur = self
                        .select_hover
                        .unwrap_or_else(|| super::super::savepage::select_index(self, select_id));
                    let next = if vk == 0x26 {
                        if cur == 0 { opts.len() - 1 } else { cur - 1 }
                    } else {
                        (cur + 1) % opts.len()
                    };
                    self.select_hover = Some(next);
                    return true;
                }
                0x20 | 0x0D => {
                    let pick = self
                        .select_hover
                        .unwrap_or_else(|| super::super::savepage::select_index(self, select_id));
                    super::super::savepage::apply_option(self, select_id, pick);
                    self.open_select = None;
                    self.select_hover = None;
                    self.focused = Some(select_id);
                    return true;
                }
                0x09 => {
                    self.open_select = None;
                    self.select_hover = None;
                    self.focused = Some(select_id);
                    self.focus_step(if shift { -1 } else { 1 });
                    return true;
                }
                _ => return false,
            }
        }

        // 「变量说明」浮层展开时按 Esc 收起
        if self.var_help && vk == 0x1B {
            self.var_help = false;
            return true;
        }

        match vk {
            // Tab / Shift+Tab 在当前页交互控件间循环移动焦点
            0x09 => {
                self.focus_step(if shift { -1 } else { 1 });
                true
            }
            // Up / Down 行间导航
            0x26 => {
                self.focus_step(-1);
                true
            }
            0x28 => {
                self.focus_step(1);
                true
            }
            // Left / Right 调节分段选择、步进数值或下拉当前项
            0x25 | 0x27 => {
                let dir: i32 = if vk == 0x25 { -1 } else { 1 };
                self.adjust_focused(dir)
            }
            // Space / Enter 激活当前聚焦控件
            0x20 | 0x0D => self.activate_focused(),
            // Delete / Backspace 清空聚焦的快捷键行
            0x2E | 0x08 => {
                let Some(id) = self.focused else {
                    return false;
                };
                if super::super::keycap::is_key_row(id) {
                    self.clear_key(id);
                    return true;
                }
                false
            }
            // Esc 清除焦点环
            0x1B if self.focused.is_some() => {
                self.focused = None;
                true
            }
            _ => false,
        }
    }

    /// `Left` (`-1`) / `Right` (`+1`) 调节聚焦控件。
    fn adjust_focused(&mut self, dir: i32) -> bool {
        let Some(id) = self.focused else {
            return false;
        };
        let Some(row) = self.find_row(id) else {
            return false;
        };
        match row.kind {
            RowKind::Segmented => {
                let count = super::super::segmented::option_count(id);
                if count == 0 {
                    return false;
                }
                let cur = super::super::segmented::current(self, id);
                let next = if dir < 0 {
                    cur.saturating_sub(1)
                } else {
                    (cur + 1).min(count - 1)
                };
                if next != cur {
                    let target = super::super::segmented::target_for_index(id, next);
                    self.dispatch_row(target, Zone::Control);
                }
                true
            }
            RowKind::Stepper => {
                super::super::tuning_page::step_gain(self, id, dir * super::super::tuning_page::GAIN_STEP_PCT)
            }
            RowKind::Select => {
                let count = super::super::savepage::select_options(id).len();
                if count == 0 {
                    return false;
                }
                let cur = super::super::savepage::select_index(self, id);
                let next = if dir < 0 {
                    cur.saturating_sub(1)
                } else {
                    (cur + 1).min(count - 1)
                };
                if next != cur {
                    super::super::savepage::apply_option(self, id, next);
                }
                true
            }
            _ => false,
        }
    }

    /// `Space` / `Enter` 激活当前聚焦控件。
    fn activate_focused(&mut self) -> bool {
        let Some(id) = self.focused else {
            return false;
        };
        let Some(row) = self.find_row(id) else {
            return false;
        };
        match row.kind {
            RowKind::Toggle | RowKind::Group => {
                self.dispatch_row(id, Zone::Control);
                true
            }
            RowKind::Button => {
                if id == RowId::CheckUpdate && !crate::update::state::is_actionable(&crate::update::state::phase()) {
                    return true;
                }
                if id == RowId::MiganModel && !super::super::link::migan_is_actionable() {
                    return true;
                }
                self.dispatch_row(id, Zone::Control);
                true
            }
            RowKind::About => {
                self.dispatch_row(RowId::CopyInfo, Zone::Control);
                true
            }
            RowKind::KeyCap => {
                self.end_capture();
                self.begin_capture(id);
                true
            }
            RowKind::Select => {
                self.open_select = Some(id);
                self.select_hover = Some(super::super::savepage::select_index(self, id));
                true
            }
            RowKind::TextInput | RowKind::MultiLineText => {
                super::super::textbox::begin_field(self, id);
                true
            }
            RowKind::Segmented => {
                let count = super::super::segmented::option_count(id);
                if count > 0 {
                    let next = (super::super::segmented::current(self, id) + 1) % count;
                    let target = super::super::segmented::target_for_index(id, next);
                    self.dispatch_row(target, Zone::Control);
                }
                true
            }
            RowKind::Stepper => super::super::tuning_page::toggle_gain_reset(self, id),
            RowKind::Readonly if id == RowId::QuickDir => {
                super::super::savepage::on_click(self, id);
                true
            }
            RowKind::Readonly | RowKind::Heading => false,
        }
    }

    /// 热键捕获键盘输入。
    pub(in crate::settings::panel) fn on_key(&mut self, vk: u32) {
        if self.capturing.is_none() {
            return;
        }
        match vk {
            0x1B => self.end_capture(), // Esc 取消
            // 纯修饰键：继续等待主键
            0x10 | 0x11 | 0x12 | 0x5B | 0x5C => {}
            _ => {
                // 鼠标键不参与修饰键匹配：不记录，避免显示成「Ctrl+侧键」却不生效
                let mods = if crate::app::mouse::is_mouse_key(vk) {
                    0
                } else {
                    held_modifiers()
                };
                self.apply_captured_key(vk, mods);
            }
        }
    }

    /// 将捕获到的 `(vk, mods)` 应用到当前捕获行；存在 1 个或多个冲突时展示完整冲突列表并拒绝写入。
    pub(in crate::settings::panel) fn apply_captured_key(&mut self, vk: u32, mods: u32) -> bool {
        let Some(id) = self.capturing else {
            return false;
        };
        // 与其它已配置键冲突则拒绝：热键看键+修饰，工具键按虚拟键匹配，列出全部冲突项
        let conflicts = conflicts_for(&self.config, id, vk, mods);
        if !conflicts.is_empty() {
            let effective_mods = if spec(id).is_some_and(|s| s.bind == KeyBind::Plain) {
                0
            } else {
                mods
            };
            let msg = format_conflict_message(vk, effective_mods, &conflicts);
            self.show_toast(msg, false);
            self.end_capture();
            return false;
        }
        // 写回字段由元数据表决定（热键记键+修饰，覆盖层内键 / 工具键只记虚拟键）
        if let Some(key) = spec(id) {
            key.apply(&mut self.config, vk, mods);
        }
        self.end_capture();
        self.config_dirty = true;
        true
    }

    /// 开始捕获：禁用输入法（防止按键被 IME 改写为 0xE5 等键码）。
    pub(super) fn begin_capture(&mut self, id: RowId) {
        self.capturing = Some(id);
        unsafe {
            let old = ImmAssociateContext(self.hwnd, HIMC(std::ptr::null_mut()));
            if !old.0.is_null() {
                self.ime_old = old;
            }
        }
    }

    /// 结束捕获：恢复输入法。
    pub(in crate::settings::panel) fn end_capture(&mut self) {
        self.capturing = None;
        unsafe {
            if !self.ime_old.0.is_null() {
                let _ = ImmAssociateContext(self.hwnd, self.ime_old);
                self.ime_old = HIMC(std::ptr::null_mut());
            }
        }
    }

    /// 面板关闭兜底：恢复输入法（防止异常路径残留禁用态）。
    pub(in crate::settings::panel) fn restore_ime(&mut self) {
        unsafe {
            if !self.ime_old.0.is_null() {
                let _ = ImmAssociateContext(self.hwnd, self.ime_old);
                self.ime_old = HIMC(std::ptr::null_mut());
            }
        }
        self.capturing = None;
    }
}

/// 当前按住的修饰键位（与 `HotkeyConfig::modifiers` 的 MOD_* 位一致）。
fn held_modifiers() -> u32 {
    let mut m = 0u32;
    if key_down(0x10) {
        m |= MOD_SHIFT_BIT;
    }
    if key_down(0x11) {
        m |= MOD_CTRL_BIT;
    }
    if key_down(0x12) {
        m |= MOD_ALT_BIT;
    }
    if key_down(0x5B) || key_down(0x5C) {
        m |= MOD_WIN_BIT;
    }
    m
}

fn key_down(vk: i32) -> bool {
    unsafe { GetKeyState(vk) as u16 & 0x8000 != 0 }
}

/// 拼接快捷键冲突状态文案，完整列出全部冲突动作（例如「按键 1 与「贴图、矩形」冲突，请换一个」）。
pub(in crate::settings::panel) fn format_conflict_message(vk: u32, mods: u32, conflicts: &[&str]) -> String {
    let key = key_name(vk, mods);
    let joined = conflicts.join("、");
    format!("按键 {key} 与「{joined}」冲突，请换一个")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::panel::controls::Section;

    #[test]
    fn multi_conflict_status_message_lists_all_colliding_actions() {
        let mut panel = Panel::for_test(Section::Hotkeys, crate::theme::Theme::Light);
        panel.config.hotkey.pin_key = 0x31;
        panel.config.hotkey.pin_modifiers = 0;
        panel.config.tool_keys.rect = 0x31;
        let orig_ellipse = panel.config.tool_keys.ellipse;

        panel.capturing = Some(RowId::ToolEllipse);
        assert!(!panel.apply_captured_key(0x31, 0));
        assert_eq!(panel.capturing, None);
        assert!(!panel.config_dirty);
        assert!(!panel.toast_ok);
        assert_eq!(panel.config.tool_keys.ellipse, orig_ellipse);
        let msg = panel.toast.as_deref().expect("应显示多冲突提示");
        assert!(msg.contains("与「贴图、矩形」冲突"), "实际提示：{msg}");
    }

    #[test]
    fn single_conflict_and_valid_capture_behave_cleanly() {
        let mut panel = Panel::for_test(Section::Hotkeys, crate::theme::Theme::Dark);
        // 尝试把贴图热键设为截图热键 Ctrl+1：应拦下并提示与「截图」冲突
        panel.capturing = Some(RowId::HotkeyPin);
        assert!(!panel.apply_captured_key(0x31, MOD_CTRL_BIT));
        assert!(!panel.config_dirty);
        let msg = panel.toast.as_deref().expect("应显示冲突提示");
        assert!(
            msg.contains("Ctrl+1") && msg.contains("与「截图」冲突"),
            "实际提示：{msg}"
        );

        // 改绑到空闲组合 Ctrl+Alt+F9：应正常写入
        panel.capturing = Some(RowId::HotkeyPin);
        assert!(panel.apply_captured_key(0x78, MOD_CTRL_BIT | MOD_ALT_BIT));
        assert!(panel.config_dirty);
        assert_eq!(panel.config.hotkey.pin_key, 0x78);
        assert_eq!(panel.config.hotkey.pin_modifiers, MOD_CTRL_BIT | MOD_ALT_BIT);
    }
}
