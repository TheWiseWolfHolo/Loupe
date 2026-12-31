// SPDX-License-Identifier: GPL-3.0-only
//! 重复最近一次无标注矩形输出。仅在同一窗口、同一位置且尺寸未变时允许直接输出。
use super::{Overlay, geometry::SelRect};
use crate::pin::Source;
use std::sync::Mutex;

#[derive(Clone, Copy)]
pub(super) enum Action {
    Copy,
    Quick,
    Pin,
}

#[derive(Clone, Copy)]
pub(super) struct Last {
    source: Source,
    screen: SelRect,
    action: Action,
}
static LAST: Mutex<Option<Last>> = Mutex::new(None);

impl Overlay {
    pub(super) fn capture_source(&self, sel: SelRect) -> Option<Source> {
        if self.locked_selection
            || self.history_idx.is_some()
            || self.agent_pick.is_some()
            || self.series.masked
            || !self.series.pieces.is_empty()
            || self.irregular_mask.is_some()
            || self.beautify.enabled
            || self.doc.objects().iter().any(super::history::is_cover)
        {
            return None;
        }
        let (sx, sy) = super::annotate::to_screen(sel, self.capture.origin_x, self.capture.origin_y);
        let (hwnd, _) = self.window_at_canvas(sel.x + sel.w / 2, sel.y + sel.h / 2)?;
        Source::new(hwnd, (sx, sy, sel.w as u32, sel.h as u32))
    }

    pub(super) fn snapshot_output(&self, action: Option<Action>) -> Option<Last> {
        if self.private || self.agent_pick.is_some() {
            return None;
        }
        action.and_then(|action| {
            let sel = self.selection?;
            if !self.doc.is_empty() {
                return None;
            }
            let source = self.capture_source(sel)?;
            let (x, y) = super::annotate::to_screen(sel, self.capture.origin_x, self.capture.origin_y);
            Some(Last {
                source,
                screen: SelRect { x, y, ..sel },
                action,
            })
        })
    }

    pub(super) fn remember_output(&mut self) {
        if !self.private
            && self.agent_pick.is_none()
            && let Ok(mut slot) = LAST.lock()
        {
            *slot = self.quick.repeat.take();
        }
    }

    pub(super) fn repeat_output(&mut self) {
        if self.locked_selection
            || self.private
            || self.selection.is_some()
            || self.agent_pick.is_some()
            || self.pick_record
            || self.history_idx.is_some()
            || !self.series.pieces.is_empty()
        {
            return;
        }
        let Some(last) = LAST.lock().ok().and_then(|s| *s) else {
            self.show_notice_toast("没有可直接重复的矩形截图，可用 R 恢复选区");
            return;
        };
        let mut sel = last.screen;
        sel.x -= self.capture.origin_x;
        sel.y -= self.capture.origin_y;
        if sel.x < 0
            || sel.y < 0
            || sel.x + sel.w > self.display.width() as i32
            || sel.y + sel.h > self.display.height() as i32
        {
            self.show_notice_toast("显示器布局已改变，请重新框选");
            return;
        }
        self.apply_quick_selection(sel);
        if self.capture_source(sel) != Some(last.source) {
            self.show_notice_toast("来源窗口已变化，请确认选区后输出");
            return;
        }
        match last.action {
            Action::Copy => self.on_copy(),
            Action::Pin => self.on_pin(),
            Action::Quick if self.quick.config.on_exist == crate::settings::ExistingFile::Overwrite => {
                self.show_notice_toast("快存可能覆盖文件，请确认后再保存")
            }
            Action::Quick => self.on_quick_save(),
        }
    }
}
