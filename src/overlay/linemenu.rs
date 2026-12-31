// SPDX-License-Identifier: GPL-3.0-only
//! 线型下拉的交互：展开 / 收起、点选换线型、悬停高亮。
//! 面板的布局、命中与绘制见 `overlay::toolbar::linemenu`；
//! 线型落地走 `annotate::apply_action` 的 `LineStyle` 分支（同时作用于选中对象）。

use crate::overlay::Overlay;
use crate::overlay::geometry::{expand_rect, union_rect};
use crate::overlay::popovers::ActivePopover;
use crate::overlay::toolbar::{self, linemenu::LineMenu};

impl Overlay {
    /// 展开 / 收起线型下拉（与其它浮层通过 `ActivePopover` 严格互斥）。
    pub(in crate::overlay) fn toggle_line_menu(&mut self) {
        if self.line_menu_open() {
            self.close_line_menu();
            return;
        }
        self.close_all_popups_for_switch();
        let opened = self.open_line_menu();
        let new_rect = opened.as_ref().map(|m| m.rect());
        if let Some(menu) = opened {
            self.popover = Some(ActivePopover::LineMenu(menu));
        }
        if let Some(dirty) = union_rect(new_rect, self.bar.as_ref().map(|b| b.rect)) {
            let pad = self.popover_dirty_pad();
            self.repaint(expand_rect(dirty, pad));
        }
    }

    /// 从线型格子位置弹出下拉（格子不存在或缺工具栏时不展开）。
    fn open_line_menu(&self) -> Option<LineMenu> {
        let bar = self.bar.as_ref()?;
        let btn = bar
            .hits
            .iter()
            .find(|(_, a)| *a == toolbar::Action::LineMenu)
            .map(|(r, _)| *r)?;
        let (vw, vh) = (self.display.width() as i32, self.display.height() as i32);
        Some(LineMenu::open(btn, bar.rect, vw, vh, self.ui))
    }

    /// 下拉上的左键：命中某项即切换线型并收起，点面板外则收起并退回常规流程。
    /// 返回 true 表示点击已被面板消费。
    pub(in crate::overlay) fn on_line_menu_down(&mut self, x: i32, y: i32) -> bool {
        let Some(ActivePopover::LineMenu(panel)) = self.popover.as_ref() else {
            return false;
        };
        if !panel.contains(x, y) {
            self.close_line_menu();
            return false;
        }
        let hit = panel.hit(x, y);
        let rect = panel.rect();
        self.popover = None;
        if let Some(style) = hit {
            self.apply_action(toolbar::Action::LineStyle(style));
        }
        let pad = self.popover_dirty_pad();
        self.repaint(expand_rect(rect, pad));
        true
    }

    /// 下拉悬停高亮（仅悬停项变化时重绘）。
    pub(in crate::overlay) fn on_line_menu_hover(&mut self, x: i32, y: i32) {
        let Some(ActivePopover::LineMenu(panel)) = self.popover.as_mut() else {
            return;
        };
        if panel.hover_at(x, y) {
            let rect = panel.rect();
            let pad = self.popover_dirty_pad();
            self.repaint(expand_rect(rect, pad));
        }
    }

    /// 下拉是否展开（Esc 分流用）。
    pub(in crate::overlay) fn line_menu_open(&self) -> bool {
        matches!(self.popover, Some(ActivePopover::LineMenu(_)))
    }

    /// 鼠标是否在下拉上（光标形状用）。
    pub(in crate::overlay) fn over_line_menu(&self, x: i32, y: i32) -> bool {
        matches!(self.popover.as_ref(), Some(ActivePopover::LineMenu(m)) if m.contains(x, y))
    }

    /// 收起下拉（工具栏其它按钮、Esc、框选变动）；旧面板与工具栏一并重绘（格子底色随 `line_open` 变）。
    pub(in crate::overlay) fn close_line_menu(&mut self) {
        if matches!(self.popover, Some(ActivePopover::LineMenu(_)))
            && let Some(ActivePopover::LineMenu(panel)) = self.popover.take()
        {
            let dirty = union_rect(Some(panel.rect()), self.bar.as_ref().map(|b| b.rect));
            if let Some(dirty) = dirty {
                let pad = self.popover_dirty_pad();
                self.repaint(expand_rect(dirty, pad));
            }
        }
    }
}
