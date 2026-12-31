// SPDX-License-Identifier: GPL-3.0-only
//! 字体列表面板的交互：展开/收起、点击选字、滚轮滚动、悬停高亮。
//! 面板的布局、命中与绘制见 `overlay::toolbar::fontlist`；字体变更落在 `super::apply_font`。

use std::sync::Arc;

use crate::overlay::Overlay;
use crate::overlay::geometry::{expand_rect, union_rect};
use crate::overlay::popovers::ActivePopover;
use crate::overlay::toolbar::{self, fontlist::FontPanel};

use super::FontChange;

impl Overlay {
    /// 展开 / 收起字体面板（与其它浮层通过 `ActivePopover` 严格互斥）。
    pub(in crate::overlay) fn toggle_font_list(&mut self) {
        if self.font_list_open() {
            self.close_font_list();
            return;
        }
        self.close_all_popups_for_switch();
        let opened = self.open_font_list();
        let new_rect = opened.as_ref().map(|p| p.rect);
        if let Some(panel) = opened {
            self.popover = Some(ActivePopover::FontList(panel));
        }
        if let Some(dirty) = union_rect(new_rect, self.bar.as_ref().map(|b| b.rect)) {
            let pad = self.popover_dirty_pad();
            self.repaint(expand_rect(dirty, pad));
        }
    }

    /// 从第二行字体按钮位置弹出面板（按钮不存在或缺工具栏时不展开）。
    fn open_font_list(&self) -> Option<FontPanel> {
        let bar = self.bar.as_ref()?;
        let btn = bar
            .hits
            .iter()
            .find(|(_, a)| *a == toolbar::Action::FontPick)
            .map(|(r, _)| *r)?;
        let (vw, vh) = (self.display.width() as i32, self.display.height() as i32);
        let (family, ..) = self.font_state();
        Some(FontPanel::open(btn, bar.rect, &family, vw, vh, self.ui))
    }

    /// 面板上的左键：命中某行即选中该字体并收起面板。
    /// 返回 true 表示点击已被面板消费（不再走选区/绘制流程）。
    pub(in crate::overlay) fn on_font_list_down(&mut self, x: i32, y: i32) -> bool {
        let Some(ActivePopover::FontList(panel)) = self.popover.as_ref() else {
            return false;
        };
        if !panel.contains(x, y) {
            // 点面板之外：收起面板，并把这次点击交给正常流程
            self.close_font_list();
            return false;
        }
        let hit = panel.hit(x, y);
        let rect = panel.rect;
        self.popover = None;
        if let Some(index) = hit
            && let Some(name) = crate::render::fonts::families().get(index)
        {
            self.apply_font(FontChange::Family(Arc::from(name.as_str())));
        }
        let pad = self.popover_dirty_pad();
        self.repaint(expand_rect(rect, pad));
        true
    }

    /// 面板上的滚轮：滚动列表并局部重绘。返回 true 表示已消费。
    pub(in crate::overlay) fn on_font_list_wheel(&mut self, x: i32, y: i32, delta: i16) -> bool {
        let Some(ActivePopover::FontList(panel)) = self.popover.as_mut() else {
            return false;
        };
        if !panel.contains(x, y) {
            return false;
        }
        let rect = panel.rect;
        if panel.scroll(delta) {
            let pad = self.popover_dirty_pad();
            self.repaint(expand_rect(rect, pad));
        }
        true
    }

    /// 面板悬停高亮（仅悬停行变化时重绘）。
    pub(in crate::overlay) fn on_font_list_hover(&mut self, x: i32, y: i32) {
        let Some(ActivePopover::FontList(panel)) = self.popover.as_mut() else {
            return;
        };
        if panel.hover_at(x, y) {
            let rect = panel.rect;
            let pad = self.popover_dirty_pad();
            self.repaint(expand_rect(rect, pad));
        }
    }

    /// 字体面板是否展开（Esc 分流用）。
    pub(in crate::overlay) fn font_list_open(&self) -> bool {
        matches!(self.popover, Some(ActivePopover::FontList(_)))
    }

    /// 鼠标是否在字体面板上（光标形状与滚轮分流用）。
    pub(in crate::overlay) fn over_font_list(&self, x: i32, y: i32) -> bool {
        matches!(self.popover.as_ref(), Some(ActivePopover::FontList(p)) if p.contains(x, y))
    }

    /// 收起面板（工具栏其它按钮、Esc）。
    pub(in crate::overlay) fn close_font_list(&mut self) {
        if matches!(self.popover, Some(ActivePopover::FontList(_)))
            && let Some(ActivePopover::FontList(panel)) = self.popover.take()
        {
            let dirty = union_rect(Some(panel.rect), self.bar.as_ref().map(|b| b.rect));
            if let Some(dirty) = dirty {
                let pad = self.popover_dirty_pad();
                self.repaint(expand_rect(dirty, pad));
            }
        }
    }
}
