// SPDX-License-Identifier: GPL-3.0-only
use super::*;

impl crate::overlay::Overlay {
    /// 左键按下检测是否命中外置滚动条（拖拽滑块或点击轨道跳转）。
    pub(in crate::overlay) fn on_edit_scroll_down(&mut self, x: i32, y: i32) -> bool {
        let Some(axis) = self.hit_edit_scrollbar_axis(x, y) else {
            return false;
        };
        let Some(sel) = self.selection else {
            return false;
        };
        let min_thumb = self.ui.px(THUMB_MIN_LEN_BASE);
        let (target_scroll, grab_offset) = {
            let Some(es) = self.edit_scroll.as_ref() else {
                return false;
            };
            match axis {
                ScrollAxis::Vertical => {
                    let rail = v_rail_rect(sel, self.ui);
                    let (off, len) = thumb_span(es.scroll_y, es.max_scroll_y, sel.h, es.full_h, rail.h, min_thumb);
                    let local = y - rail.y;
                    if local >= off && local <= off + len {
                        (None, local - off)
                    } else {
                        let new_off = (local - len / 2).clamp(0, (rail.h - len).max(0));
                        let next = scroll_from_thumb_offset(new_off, rail.h, len, es.max_scroll_y);
                        (Some((es.scroll_x, next)), len / 2)
                    }
                }
                ScrollAxis::Horizontal => {
                    let rail = h_rail_rect(sel, self.ui);
                    let (off, len) = thumb_span(es.scroll_x, es.max_scroll_x, sel.w, es.full_w, rail.w, min_thumb);
                    let local = x - rail.x;
                    if local >= off && local <= off + len {
                        (None, local - off)
                    } else {
                        let new_off = (local - len / 2).clamp(0, (rail.w - len).max(0));
                        let next = scroll_from_thumb_offset(new_off, rail.w, len, es.max_scroll_x);
                        (Some((next, es.scroll_y)), len / 2)
                    }
                }
            }
        };
        if let Some(es) = self.edit_scroll.as_mut() {
            es.drag = Some(ThumbDrag { axis, grab_offset });
            es.hover_axis = Some(axis);
            es.bar_alpha = ACTIVE_ALPHA;
            es.bar_target = ACTIVE_ALPHA;
        }
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = SetCapture(self.hwnd);
            }
        }
        if let Some((nx, ny)) = target_scroll {
            self.scroll_edit_to(nx, ny);
        } else {
            self.repaint_edit_scrollbars_only();
        }
        true
    }

    /// 拖拽外置滚动条滑块期间更新滚动偏移。
    pub(in crate::overlay) fn on_edit_scroll_move(&mut self, x: i32, y: i32) -> bool {
        let Some(drag) = self.edit_scroll.as_ref().and_then(|s| s.drag) else {
            return false;
        };
        let Some(sel) = self.selection else {
            return true;
        };
        let min_thumb = self.ui.px(THUMB_MIN_LEN_BASE);
        let (nx, ny) = {
            let Some(es) = self.edit_scroll.as_ref() else {
                return true;
            };
            match drag.axis {
                ScrollAxis::Vertical => {
                    let rail = v_rail_rect(sel, self.ui);
                    let (_, len) = thumb_span(es.scroll_y, es.max_scroll_y, sel.h, es.full_h, rail.h, min_thumb);
                    let new_off = (y - rail.y - drag.grab_offset).clamp(0, (rail.h - len).max(0));
                    (
                        es.scroll_x,
                        scroll_from_thumb_offset(new_off, rail.h, len, es.max_scroll_y),
                    )
                }
                ScrollAxis::Horizontal => {
                    let rail = h_rail_rect(sel, self.ui);
                    let (_, len) = thumb_span(es.scroll_x, es.max_scroll_x, sel.w, es.full_w, rail.w, min_thumb);
                    let new_off = (x - rail.x - drag.grab_offset).clamp(0, (rail.w - len).max(0));
                    (
                        scroll_from_thumb_offset(new_off, rail.w, len, es.max_scroll_x),
                        es.scroll_y,
                    )
                }
            }
        };
        self.scroll_edit_to(nx, ny);
        true
    }

    /// 结束外置滚动条滑块拖拽。
    pub(in crate::overlay) fn on_edit_scroll_up(&mut self) -> bool {
        let was_dragging = self.edit_scroll.as_mut().is_some_and(|s| s.drag.take().is_some());
        if !was_dragging {
            return false;
        }
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = ReleaseCapture();
            }
        }
        self.wake_edit_scrollbars();
        self.repaint_edit_scrollbars_only();
        true
    }

    /// 鼠标悬停更新外置滚动条展开高亮态。
    pub(in crate::overlay) fn on_edit_scroll_hover(&mut self, x: i32, y: i32) {
        if self.edit_scroll.is_none() || self.edit_scrollbar_dragging() {
            return;
        }
        let next = self.hit_edit_scrollbar_axis(x, y);
        let changed = {
            let Some(es) = self.edit_scroll.as_mut() else {
                return;
            };
            if es.hover_axis == next {
                false
            } else {
                es.hover_axis = next;
                if next.is_some() {
                    es.bar_target = ACTIVE_ALPHA;
                } else {
                    es.last_activity = Some(Instant::now());
                }
                true
            }
        };
        if changed {
            self.arm_fade_timer();
            self.repaint_edit_scrollbars_only();
        }
    }

    /// 滚动模式下拦截鼠标滚轮：
    /// - 裸滚轮：垂直滚动（仅水平可滚时自动水平滚动）；
    /// - `Shift+滚轮`：水平滚动；
    /// - `Alt+滚轮` / `Ctrl+滚轮`：返回 `false` 交给外层调节线宽/字号/强度或不透明度。
    pub(in crate::overlay) fn on_edit_scroll_wheel(
        &mut self,
        ox: i32,
        oy: i32,
        delta: i16,
        ctrl: bool,
        shift: bool,
        alt: bool,
    ) -> bool {
        let Some(es) = self.edit_scroll.as_ref() else {
            return false;
        };
        if ctrl || alt {
            return false;
        }
        // 工具栏胶囊上滚轮由工具栏接管；画布或滚槽内、以及拖拽标注途中一律由视口滚动接管
        let over_bar = self.bar.as_ref().is_some_and(|b| b.contains_chrome(ox, oy));
        if over_bar && !self.is_canvas_dragging() {
            return false;
        }
        let (nx, ny) = if shift && es.has_h() {
            (apply_wheel_scroll(es.scroll_x, es.max_scroll_x, delta), es.scroll_y)
        } else if es.has_v() {
            (es.scroll_x, apply_wheel_scroll(es.scroll_y, es.max_scroll_y, delta))
        } else if es.has_h() {
            (apply_wheel_scroll(es.scroll_x, es.max_scroll_x, delta), es.scroll_y)
        } else {
            return false;
        };
        let _ = self.scroll_edit_to(nx, ny);
        true
    }

    /// 水平滚轮 / 触控板双指横滑（`WM_MOUSEHWHEEL`）。
    pub(in crate::overlay) fn on_edit_scroll_hwheel(&mut self, delta: i16) -> bool {
        let Some(es) = self.edit_scroll.as_ref() else {
            return false;
        };
        if !es.has_h() {
            return false;
        }
        // Win32 WM_MOUSEHWHEEL 正值向右滚，与 apply_wheel_scroll 的符号相反
        let nx = apply_wheel_scroll(es.scroll_x, es.max_scroll_x, delta.saturating_neg());
        let _ = self.scroll_edit_to(nx, es.scroll_y);
        true
    }

    /// 滚动模式下键盘翻页（PageUp / PageDown / Home / End）及无选中对象时的方向键微滚。
    pub(in crate::overlay) fn on_edit_scroll_key(&mut self, vk: u32, shift: bool) -> bool {
        let Some(sel) = self.selection else {
            return false;
        };
        let Some(es) = self.edit_scroll.as_ref() else {
            return false;
        };
        let page_y = ((sel.h as f32) * 0.85).round().max(64.0) as i32;
        let page_x = ((sel.w as f32) * 0.85).round().max(64.0) as i32;
        let step = if shift { 160 } else { 48 };
        let (sx, sy) = (es.scroll_x, es.scroll_y);
        let (mx, my) = (es.max_scroll_x, es.max_scroll_y);
        match vk {
            0x21 => {
                // PageUp
                if my > 0 {
                    self.scroll_edit_to(sx, sy - page_y);
                } else {
                    self.scroll_edit_to(sx - page_x, sy);
                }
                true
            }
            0x22 => {
                // PageDown
                if my > 0 {
                    self.scroll_edit_to(sx, sy + page_y);
                } else {
                    self.scroll_edit_to(sx + page_x, sy);
                }
                true
            }
            0x24 => {
                // Home
                self.scroll_edit_to(0, 0);
                true
            }
            0x23 => {
                // End
                self.scroll_edit_to(mx, my);
                true
            }
            0x26 if self.selected.is_none() && my > 0 => {
                self.scroll_edit_by(0, -step);
                true
            }
            0x28 if self.selected.is_none() && my > 0 => {
                self.scroll_edit_by(0, step);
                true
            }
            0x25 if self.selected.is_none() && mx > 0 => {
                self.scroll_edit_by(-step, 0);
                true
            }
            0x27 if self.selected.is_none() && mx > 0 => {
                self.scroll_edit_by(step, 0);
                true
            }
            _ => false,
        }
    }

    /// 滚动模式下开始画布拖拽时捕获鼠标，保证拖到视口上下边缘外侧时仍持续触发边缘自动滚动。
    pub(in crate::overlay) fn begin_canvas_capture(&mut self) {
        if let Some(es) = self.edit_scroll.as_mut()
            && !es.capturing_canvas
            && !self.hwnd.0.is_null()
        {
            es.capturing_canvas = true;
            unsafe {
                let _ = SetCapture(self.hwnd);
            }
        }
    }

    /// 结束画布拖拽时释放鼠标捕获并停用边缘自动滚动定时器。
    pub(in crate::overlay) fn end_canvas_capture(&mut self) {
        self.stop_edge_autoscroll();
        if let Some(es) = self.edit_scroll.as_mut()
            && es.capturing_canvas
        {
            es.capturing_canvas = false;
            if !self.hwnd.0.is_null() {
                unsafe {
                    let _ = ReleaseCapture();
                }
            }
        }
    }

    /// 拖拽标注移动期间检查光标是否接近/越出视口边界，动态启停 16ms 边缘自动滚动定时器。
    pub(in crate::overlay) fn sync_edge_autoscroll(&mut self, x: i32, y: i32) {
        let Some(sel) = self.selection else {
            self.stop_edge_autoscroll();
            return;
        };
        let vel = {
            let Some(es) = self.edit_scroll.as_ref() else {
                return;
            };
            if !self.is_canvas_dragging() {
                (0, 0)
            } else {
                edge_autoscroll_velocity(
                    (x, y),
                    sel,
                    (es.scroll_x, es.scroll_y),
                    (es.max_scroll_x, es.max_scroll_y),
                    self.ui,
                )
            }
        };
        if vel == (0, 0) {
            self.stop_edge_autoscroll();
            return;
        }
        let need_timer = {
            let Some(es) = self.edit_scroll.as_mut() else {
                return;
            };
            es.edge_vel = vel;
            if !es.edge_timer_active {
                es.edge_timer_active = true;
                true
            } else {
                false
            }
        };
        if need_timer && !self.hwnd.0.is_null() {
            unsafe {
                let _ = SetTimer(Some(self.hwnd), EDGE_SCROLL_TIMER_ID, EDGE_SCROLL_INTERVAL_MS, None);
            }
        }
    }

    /// 停用边缘自动滚动定时器（空闲 0% CPU）。
    pub(in crate::overlay) fn stop_edge_autoscroll(&mut self) {
        let Some(es) = self.edit_scroll.as_mut() else {
            return;
        };
        es.edge_vel = (0, 0);
        if es.edge_timer_active {
            es.edge_timer_active = false;
            if !self.hwnd.0.is_null() {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), EDGE_SCROLL_TIMER_ID);
                }
            }
        }
    }

    /// 16ms 边缘自动滚动心跳：推进视口并同步更新当前拖拽终点，触顶/触底后立即停表。
    pub(in crate::overlay) fn on_edge_scroll_timer(&mut self) {
        if !self.is_canvas_dragging() {
            self.stop_edge_autoscroll();
            return;
        }
        let Some(sel) = self.selection else {
            self.stop_edge_autoscroll();
            return;
        };
        let vel = {
            let Some(es) = self.edit_scroll.as_ref() else {
                return;
            };
            edge_autoscroll_velocity(
                self.last_cursor,
                sel,
                (es.scroll_x, es.scroll_y),
                (es.max_scroll_x, es.max_scroll_y),
                self.ui,
            )
        };
        if vel == (0, 0) {
            self.stop_edge_autoscroll();
            return;
        }
        if !self.scroll_edit_by(vel.0, vel.1) {
            self.stop_edge_autoscroll();
        }
    }

    /// 16ms 滚动条展开/回落平滑过渡心跳，到位即自动停表（空闲 0% CPU）。
    pub(in crate::overlay) fn on_edit_scroll_fade_timer(&mut self) {
        let (repaint, stop) = {
            let Some(es) = self.edit_scroll.as_mut() else {
                return;
            };
            if es.drag.is_some() || es.hover_axis.is_some() {
                es.bar_target = ACTIVE_ALPHA;
            } else if es
                .last_activity
                .is_some_and(|t| t.elapsed().as_millis() >= IDLE_HIDE_DELAY_MS)
            {
                es.bar_target = REST_ALPHA;
            }

            let diff = es.bar_target - es.bar_alpha;
            if diff.abs() < 0.02 {
                es.bar_alpha = es.bar_target;
                let waiting_idle = es.drag.is_none()
                    && es.hover_axis.is_none()
                    && es.bar_target > REST_ALPHA + 0.01
                    && es.last_activity.is_some();
                (false, !waiting_idle)
            } else {
                es.bar_alpha = (es.bar_alpha + diff * 0.24).clamp(REST_ALPHA, ACTIVE_ALPHA);
                (true, false)
            }
        };
        if repaint {
            self.repaint_edit_scrollbars_only();
        }
        if stop {
            self.kill_fade_timer();
        }
    }

    /// 窗口失去鼠标捕获时安全收尾（防止卡在拖拽或定时器状态）。
    pub(in crate::overlay) fn on_edit_scroll_capture_lost(&mut self) {
        self.stop_edge_autoscroll();
        if let Some(es) = self.edit_scroll.as_mut() {
            es.drag = None;
            es.capturing_canvas = false;
        }
    }
}
