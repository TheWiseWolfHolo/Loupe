// SPDX-License-Identifier: GPL-3.0-only
//! 控件级捕捉的覆盖层侧调度（二级）：缓存驱动的异步 UIA 请求、
//! 回包合入、`Tab` 切换、滚轮爬层级、过渡动画与脏区重绘接线。
//!
//! 真正跑 UIA 的是 `uia` 的 worker 线程；这里保证 UI 线程永不等待，且每个窗口的
//! 回包都会合入空间缓存，不因光标移走而浪费已扫描的数据。

use std::time::{Duration, Instant};

use windows::Win32::Foundation::POINT;
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

use super::super::geometry::{SelRect, expand_rect, union_rect};
use super::super::uia::RequestMode;
use super::{ClimbOutcome, anim, candidate_text_rect};

impl super::super::Overlay {
    /// 发一次控件级查询：只在开关打开、窗口未熔断时。
    pub(in crate::overlay) fn request_controls(
        &mut self,
        hwnd: isize,
        sx: i32,
        sy: i32,
        frame: SelRect,
        mode: RequestMode,
    ) {
        // 幂等：worker 已在 `run` 里起来时这句是空操作。传的必须是覆盖层自己的句柄
        // （worker 拿它 `PostMessage` 唤醒），不是被吸附的目标窗口。
        self.uia.spawn(self.hwnd);
        // worker 全程用屏幕物理像素：窗口边框加上抓屏原点，保证副屏（负坐标）下裁剪正确
        let (ox, oy) = (self.capture.origin_x, self.capture.origin_y);
        let screen_frame = (frame.x + ox, frame.y + oy, frame.w, frame.h);
        let _ = self.uia.request(hwnd, sx, sy, screen_frame, mode);
    }

    /// 根据空间缓存完备度与当前最深命中，决定是否发起异步 `Snapshot` 或 `DrillOnly`。
    pub(super) fn maybe_request_controls(
        &mut self,
        hwnd: isize,
        x: i32,
        y: i32,
        frame: SelRect,
        deepest: Option<SelRect>,
    ) {
        if self.uia.is_in_flight_for(hwnd) {
            return;
        }
        let Some(mode) = self.snap.needed_request(hwnd, frame, x, y, deepest) else {
            return;
        };
        let (ox, oy) = (self.capture.origin_x, self.capture.origin_y);
        self.request_controls(hwnd, x + ox, y + oy, frame, mode);
    }

    /// 控件级回包（`WM_SNAP_RESULT`）：一次性取走全部排队的回包并合入每窗口缓存，
    /// 再用当前真实光标位置做纯 Rust 极速命中（~0.01ms）立即刷新候选。
    pub(in crate::overlay) fn on_uia_reply(&mut self) {
        let replies = self.uia.take_all();
        if replies.is_empty() {
            return;
        }
        let (ox, oy) = (self.capture.origin_x, self.capture.origin_y);
        for reply in replies {
            let frame = SelRect {
                x: reply.frame.0 - ox,
                y: reply.frame.1 - oy,
                w: reply.frame.2,
                h: reply.frame.3,
            };
            let rects = reply
                .rects
                .into_iter()
                .map(|(x, y, w, h)| SelRect {
                    x: x - ox,
                    y: y - oy,
                    w,
                    h,
                })
                .collect();
            let drilled = reply.drilled_point.map(|(px, py)| (px - ox, py - oy));
            self.snap
                .merge_cache(reply.hwnd, frame, rects, reply.is_complete, drilled);
        }
        // 已关闭控件捕捉、已有选区或按下待定中（`pending.rect` 已定死）：
        // 数据已安全合入缓存，此刻不改动界面上的候选。
        if !self.snap_enabled() || !self.control_snap || self.snap.hwnd() == 0 || self.snap.pending.is_some() {
            return;
        }
        let mut cur = POINT::default();
        if unsafe { GetCursorPos(&mut cur) }.is_err() {
            return;
        }
        let (cx, cy) = (cur.x - ox, cur.y - oy);
        let hit = self.snap.apply_cached_at(cx, cy);
        if let Some(target) = hit.target {
            self.snap_to(target, true);
        }
        if let Some(win) = self.snap.window() {
            self.maybe_request_controls(self.snap.hwnd(), cx, cy, win, hit.deepest);
        }
    }

    /// `Tab` 切换「整窗吸附 <-> 控件级捕捉」（PixPin 习惯），并立即按当前光标刷新候选。
    /// 仅在吸附可用且无待定按下时生效；返回是否消费按键。
    pub(in crate::overlay) fn toggle_control_snap(&mut self) -> bool {
        if !self.snap_enabled() || self.snap.pending.is_some() {
            return false;
        }
        self.control_snap = !self.control_snap;
        let mut p = POINT::default();
        let cursor = unsafe { GetCursorPos(&mut p) }
            .ok()
            .map(|()| (p.x - self.capture.origin_x, p.y - self.capture.origin_y));
        if self.control_snap {
            self.snap.invalidate_query();
            if let Some((x, y)) = cursor {
                self.update_snap(x, y);
            }
        } else if let Some(win) = self.snap.reset_to_window() {
            if self.snap.candidate != Some(win) {
                self.snap_to(win, true);
            } else {
                anim::arm_timer(self.hwnd, false);
            }
        } else if let Some((x, y)) = cursor {
            self.update_snap(x, y);
        }
        true
    }

    /// 滚轮爬层级：在候选上滚动，上往父级、下往更深；`min_interval` 内节流避免连跳多级。
    /// 返回是否消费了这次滚动。
    pub(in crate::overlay) fn climb_snap(&mut self, up: bool, now: Instant, min_interval: Duration) -> bool {
        if self.snap.hwnd() == 0 || self.locked_selection || self.selection.is_some() {
            return false;
        }
        // 按下待定中：候选已被 `pending.rect` 定死，再改会让松手选中另一块矩形
        if self.snap.pending.is_some() {
            return false;
        }
        // 只在移动态爬层级：绘制态的滚轮保留给线宽/字号/模糊半径
        if self.mode.tool().is_some() {
            return false;
        }
        match self.snap.climb_throttled(up, now, min_interval) {
            ClimbOutcome::Moved(target) => {
                self.snap_to(target, true);
                true
            }
            ClimbOutcome::Throttled => true,
            ClimbOutcome::Ignored => false,
        }
    }

    /// 候选改成 `target`：任一边至少移动 6px 就做 60ms 三次缓出过渡，否则直接跳。
    /// 启动过渡时立刻推进并绘制第 1 帧，消除起步等待定时器首跳的延迟。
    pub(super) fn snap_to(&mut self, target: SelRect, present: bool) {
        let prev = self.snap.candidate;
        let prev_window = self.snap.take_prev_window();
        let windows = if prev_window.is_some() {
            [prev_window, self.snap.window()]
        } else {
            [None, None]
        };
        if present && prev.is_some_and(|p| anim::worth_animating(p, target)) {
            self.snap.start_anim(target);
            if let Some((frame_prev, frame_next, done)) = self.snap.anim_tick() {
                anim::arm_timer(self.hwnd, !done);
                self.repaint_snap(Some(frame_prev), Some(frame_next), windows, true);
                return;
            }
        }
        if present {
            anim::arm_timer(self.hwnd, false);
        }
        self.snap.set_candidate(target);
        self.repaint_snap(prev, Some(target), windows, present);
    }

    /// 候选过渡定时器到点：推一帧并重绘脏区；结束时收掉定时器。
    pub(in crate::overlay) fn on_snap_anim_timer(&mut self) {
        match self.snap.anim_tick() {
            Some((prev, next, done)) => {
                if done {
                    anim::arm_timer(self.hwnd, false);
                }
                self.repaint_snap(Some(prev), Some(next), [None, None], true);
            }
            None => anim::arm_timer(self.hwnd, false),
        }
    }

    /// 重绘脏区：`old` / `new` 是候选矩形（含边框与尺寸提示），
    /// `windows` 是换窗口时要整块重绘的窗口矩形（半亮 <-> 暗）。
    pub(in crate::overlay) fn repaint_snap(
        &mut self,
        old: Option<SelRect>,
        new: Option<SelRect>,
        windows: [Option<SelRect>; 2],
        present: bool,
    ) {
        let (vw, vh) = (self.display.width() as i32, self.display.height() as i32);
        let pad = self.ui.px(4.0).max(3);
        let mut dirty = None;
        for r in [old, new].into_iter().flatten() {
            let a = expand_rect(r, pad);
            let b = expand_rect(candidate_text_rect(r, vw, vh, self.ui), pad);
            dirty = union_rect(union_rect(dirty, Some(a)), Some(b));
        }
        for r in windows.into_iter().flatten() {
            dirty = union_rect(dirty, Some(expand_rect(r, pad)));
        }
        if let Some(d) = dirty {
            if present {
                self.repaint(d);
            } else {
                self.draw_region(d);
            }
        }
    }
}
