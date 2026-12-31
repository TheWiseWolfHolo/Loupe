// SPDX-License-Identifier: GPL-3.0-only
use super::*;

impl crate::overlay::Overlay {
    /// 当前是否处于超长/超宽 1:1 可滚动标注模式。
    pub(in crate::overlay) fn is_edit_scrollable(&self) -> bool {
        self.edit_scroll.is_some()
    }

    /// 是否允许常规导出动作（复制 / 保存 / 快速保存 / 贴图 / 更多菜单）：
    /// 普通截图与长截图独立标注为真；既有贴图重编辑（写回原贴图）为假。
    pub(in crate::overlay) fn can_export_outputs(&self) -> bool {
        !self.locked_selection || self.standalone_edit
    }

    /// 当前滚动画布偏移量（非滚动模式恒为 `(0, 0)`）。
    pub(in crate::overlay) fn edit_scroll_offset(&self) -> (i32, i32) {
        self.edit_scroll.as_ref().map_or((0, 0), |s| (s.scroll_x, s.scroll_y))
    }

    /// 覆盖层画布坐标 → 文档坐标（用于对象命中、起笔、拖拽、擦除、文本落点）。
    pub(in crate::overlay) fn canvas_to_doc(&self, x: i32, y: i32) -> (i32, i32) {
        let (sx, sy) = self.edit_scroll_offset();
        (x + sx, y + sy)
    }

    /// 文档空间矩形 → 覆盖层画布空间矩形（用于脏区重绘）。
    pub(in crate::overlay) fn doc_rect_to_canvas(&self, r: SelRect) -> SelRect {
        let (sx, sy) = self.edit_scroll_offset();
        SelRect {
            x: r.x - sx,
            y: r.y - sy,
            w: r.w,
            h: r.h,
        }
    }

    /// 标注允许绘制与移动的完整文档边界（滚动模式下为完整 1:1 原图范围）。
    pub(in crate::overlay) fn doc_bounds(&self) -> Option<SelRect> {
        let sel = self.selection?;
        if let Some(es) = self.edit_scroll.as_ref() {
            Some(SelRect {
                x: sel.x,
                y: sel.y,
                w: es.full_w,
                h: es.full_h,
            })
        } else {
            Some(sel)
        }
    }

    /// 底部外置水平滚动槽高度（供工具栏自动下移避让）。
    pub(in crate::overlay) fn edit_scroll_bottom_gutter(&self) -> i32 {
        if self.edit_scroll.as_ref().is_some_and(EditScroll::has_h) {
            self.ui.px(RAIL_GUTTER_BASE)
        } else {
            0
        }
    }

    /// 是否正在画布内拖拽标注、对象、控制柄或橡皮擦。
    pub(in crate::overlay) fn is_canvas_dragging(&self) -> bool {
        self.draft.is_some() || self.obj_drag.is_some() || self.ctrl_drag.is_some() || self.erasing
    }

    /// 光标是否位于外置滚动条区域。
    pub(in crate::overlay) fn over_edit_scrollbar(&self, x: i32, y: i32) -> bool {
        self.hit_edit_scrollbar_axis(x, y).is_some()
    }

    /// 是否正在拖拽外置滚动条滑块。
    pub(in crate::overlay) fn edit_scrollbar_dragging(&self) -> bool {
        self.edit_scroll.as_ref().is_some_and(|s| s.drag.is_some())
    }

    pub(super) fn hit_edit_scrollbar_axis(&self, x: i32, y: i32) -> Option<ScrollAxis> {
        let sel = self.selection?;
        let es = self.edit_scroll.as_ref()?;
        if es.has_v() && in_rect(hit_rail_rect(v_rail_rect(sel, self.ui), self.ui), x, y) {
            return Some(ScrollAxis::Vertical);
        }
        if es.has_h() && in_rect(hit_rail_rect(h_rail_rect(sel, self.ui), self.ui), x, y) {
            return Some(ScrollAxis::Horizontal);
        }
        None
    }

    /// 仅重绘滚动视口、外置滚动槽与顶部位置胶囊区域。
    pub(in crate::overlay) fn repaint_edit_scroll_view(&mut self) {
        let Some(sel) = self.selection else {
            return;
        };
        let Some(es) = self.edit_scroll.as_ref() else {
            return;
        };
        let mut dirty = expand_rect(sel, self.ui.px(4.0).max(4));
        if es.has_v() {
            dirty = union_rect(Some(dirty), Some(expand_rect(v_rail_rect(sel, self.ui), 4))).unwrap_or(dirty);
        }
        if es.has_h() {
            dirty = union_rect(Some(dirty), Some(expand_rect(h_rail_rect(sel, self.ui), 4))).unwrap_or(dirty);
        }
        let pill_area = SelRect {
            x: 0,
            y: (sel.y - self.ui.px(TOP_HUD_H_BASE + TOP_HUD_GAP_BASE) - 10).max(0),
            w: self.display.width() as i32,
            h: self.ui.px(TOP_HUD_H_BASE + TOP_HUD_GAP_BASE) + 14,
        };
        dirty = union_rect(Some(dirty), Some(pill_area)).unwrap_or(dirty);
        self.repaint(dirty);
    }

    /// 仅重绘外置滚动槽（用于悬停与渐隐动画，免重绘整张视口）。
    pub(super) fn repaint_edit_scrollbars_only(&mut self) {
        let Some(sel) = self.selection else {
            return;
        };
        let Some((has_v, has_h)) = self.edit_scroll.as_ref().map(|es| (es.has_v(), es.has_h())) else {
            return;
        };
        if has_v {
            self.repaint(expand_rect(v_rail_rect(sel, self.ui), 4));
        }
        if has_h {
            self.repaint(expand_rect(h_rail_rect(sel, self.ui), 4));
        }
    }

    pub(super) fn arm_fade_timer(&mut self) {
        let Some(es) = self.edit_scroll.as_mut() else {
            return;
        };
        if es.fade_timer_active || self.hwnd.0.is_null() {
            return;
        }
        es.fade_timer_active = true;
        unsafe {
            let _ = SetTimer(Some(self.hwnd), FADE_TIMER_ID, FADE_INTERVAL_MS, None);
        }
    }

    pub(super) fn kill_fade_timer(&mut self) {
        let Some(es) = self.edit_scroll.as_mut() else {
            return;
        };
        if !es.fade_timer_active {
            return;
        }
        es.fade_timer_active = false;
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), FADE_TIMER_ID);
            }
        }
    }

    pub(super) fn wake_edit_scrollbars(&mut self) {
        if let Some(es) = self.edit_scroll.as_mut() {
            es.last_activity = Some(Instant::now());
            es.bar_target = ACTIVE_ALPHA;
        }
        self.arm_fade_timer();
    }

    /// 滚动到绝对偏移量；若发生位移则同步活跃拖拽端点、IME 位置并重绘视口。
    pub(in crate::overlay) fn scroll_edit_to(&mut self, next_x: i32, next_y: i32) -> bool {
        let changed = {
            let Some(es) = self.edit_scroll.as_mut() else {
                return false;
            };
            let cx = next_x.clamp(0, es.max_scroll_x);
            let cy = next_y.clamp(0, es.max_scroll_y);
            if cx == es.scroll_x && cy == es.scroll_y {
                false
            } else {
                es.scroll_x = cx;
                es.scroll_y = cy;
                true
            }
        };
        if !changed {
            return false;
        }
        self.wake_edit_scrollbars();
        if self.text_edit.is_some() {
            self.sync_ime_window_pos();
        }
        // 拖拽标注中同步推进当前终点：滚轮边滚边画 / 边缘自动滚动零漂移
        if self.is_canvas_dragging() {
            self.sync_active_drag_to_cursor();
        }
        self.repaint_edit_scroll_view();
        true
    }

    /// 相对当前偏移量增量滚动。
    pub(in crate::overlay) fn scroll_edit_by(&mut self, dx: i32, dy: i32) -> bool {
        let (sx, sy) = self.edit_scroll_offset();
        self.scroll_edit_to(sx + dx, sy + dy)
    }

    /// 将正在进行的草稿 / 对象移动 / 曲线控制柄 / 橡皮擦同步到最新光标对应的文档坐标。
    pub(in crate::overlay) fn sync_active_drag_to_cursor(&mut self) {
        let (cx, cy) = self.last_cursor;
        let shift = crate::overlay::wndproc::shift_down();
        if self.erasing {
            self.erase_at(cx, cy);
        } else if self.obj_drag.is_some() {
            self.drag_obj(cx, cy, shift);
        } else if self.ctrl_drag.is_some() {
            self.drag_control(cx, cy);
        } else if self.draft.is_some() {
            self.update_draft(cx, cy, shift);
        }
    }
}
