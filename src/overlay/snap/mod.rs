// SPDX-License-Identifier: GPL-3.0-only
//! 窗口吸附：没有选区时悬停高亮光标下的顶层窗口或子控件矩形，
//! 单击即选中；按下后拖出 `CLICK_SLOP` 退回自由框选。候选只在没有选区时存在，与选中态互斥。
//! 命中查询见 `hit`，候选框绘制见 `draw`，过渡动画见 `anim`，空间缓存见 `cache`，
//! UIA 异步调度、`Tab` 切换、滚轮爬层级与重绘见 `control`。

mod anim;
mod cache;
mod control;
mod draw;
mod hit;
mod levels;

pub(in crate::overlay) use draw::{draw_candidate, draw_candidate_multi_hover, shade_candidate};
pub(crate) use hit::{dwm_frame_rect, is_cloaked};

use std::time::{Duration, Instant};

use windows::Win32::Foundation::POINT;
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

use super::geometry::{SelRect, text_rect};
use super::surface::DIM_K;
use super::ui::Ui;
use super::uia::RequestMode;

/// 窗口候选的亮度：在原图基础上只压暗四分之一（约 88% / 225）。
/// 控件级下钻后形成「桌面暗 < 窗口半亮 < 控件全亮」三档层次。
pub(super) const CAND_K: u32 = DIM_K + (256 - DIM_K) * 3 / 4;

/// 按当前压暗程度算出的候选亮度（默认压暗下等于 `CAND_K`）。
pub(super) fn cand_k() -> u32 {
    let dim = super::surface::dim_k();
    dim + (256 - dim) * 3 / 4
}

const _: () = assert!(CAND_K > DIM_K && CAND_K < 256, "候选亮度必须在暗图与原图之间");
const _: () = assert!(
    CAND_K >= 215 && CAND_K <= 240,
    "窗口档应取约 88%（225），别偏回 76% 也别贴近全亮"
);

/// 按下时的「候选待定」：按下点 + 候选矩形（拖出阈值就作废，见 `interaction::mouse`）。
#[derive(Clone, Copy)]
pub(super) struct Pending {
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) rect: SelRect,
}

/// 已完成快照窗口内，在大元素里再次触发深层补钻的最小光标步长（像素）。
const REQUERY_STEP: i32 = 24;

/// 候选框过渡定时器 id（实现在 `anim`，转发给 `wndproc` 与 `recapture`）。
pub(super) const ANIM_TIMER_ID: usize = anim::TIMER_ID;

/// 缓存命中查询结果：`target` 为需要切换到的新候选，`deepest` 为当前坐标最深命中矩形。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct CacheHit {
    pub(super) target: Option<SelRect>,
    pub(super) deepest: Option<SelRect>,
}

/// 滚轮爬层级节流结果。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum ClimbOutcome {
    /// 无可爬层级或已到顶/到底，未消费滚轮。
    Ignored,
    /// 处于节流冷却窗口内，消费本次滚轮但不连跳层级。
    Throttled,
    /// 成功切换到相邻层级矩形。
    Moved(SelRect),
}

/// 吸附状态。
#[derive(Default)]
pub(super) struct Snap {
    /// 当前要高亮的矩形（覆盖层坐标）：整窗或已识别出的控件。
    pub(super) candidate: Option<SelRect>,
    /// 候选对应的窗口句柄（原生值，0 = 无候选）。
    hwnd: isize,
    /// 当前窗口的整窗矩形（候选的兜底层级，控件级回包未到时就是它）。
    window: Option<SelRect>,
    /// 上一帧画过的窗口矩形：换窗口或窗口移动时要从半亮改回暗。
    prev_window: Option<SelRect>,
    /// 当前光标下的控件层级（由深到浅，已裁到窗口内）。
    levels: levels::Levels,
    /// 最近一次滚轮爬层级时刻（防无阻尼滚轮或精密触控板一划连跳多级）。
    last_climb: Option<Instant>,
    /// 每窗口空间矩形缓存（跨鼠标移动和切窗持久保留，直到截图结束或再次截图）。
    cache: cache::WindowCache,
    /// 正在做的大小过渡（`None` = 静止）。
    anim: Option<anim::Anim>,
    /// 按下但还没决定选候选还是自由框选。
    pub(super) pending: Option<Pending>,
}

impl Snap {
    pub(super) fn hwnd(&self) -> isize {
        self.hwnd
    }

    pub(super) fn window(&self) -> Option<SelRect> {
        self.window
    }

    /// 当前逻辑目标矩形：过渡中取动画终点，静止时取当前显示候选，避免反复重启相同动画。
    pub(super) fn target_candidate(&self) -> Option<SelRect> {
        self.anim.map_or(self.candidate, |a| Some(a.target()))
    }

    /// 切换候选窗口但保留当前屏幕显示中的 `candidate`，便于 `snap_to` 直接平滑过渡到新目标。
    pub(super) fn begin_window(&mut self, hwnd: isize, rect: SelRect) {
        self.hwnd = hwnd;
        self.prev_window = self.window;
        self.window = Some(rect);
        self.levels.clear();
        self.last_climb = None;
    }

    pub(super) fn take_prev_window(&mut self) -> Option<SelRect> {
        self.prev_window.take()
    }

    /// 当前候选是否已下钻到控件层（比整窗更细）：决定渲染时要不要回贴原图成全亮。
    pub(super) fn is_finer_than_window(&self) -> bool {
        matches!((self.candidate, self.window), (Some(c), Some(w)) if c != w)
    }

    /// 合入 UIA worker 返回的一批矩形到空间缓存。
    pub(super) fn merge_cache(
        &mut self,
        hwnd: isize,
        frame: SelRect,
        rects: Vec<SelRect>,
        is_complete: bool,
        drilled_point: Option<(i32, i32)>,
    ) {
        self.cache.merge(hwnd, frame, rects, is_complete, drilled_point);
    }

    /// 用空间缓存计算当前窗口在 `(x, y)` 处的命中层级（~0.01ms）。
    /// 若命中栈与当前一致则保留用户滚轮已爬过的档位；若光标移到无控件区域且离开旧候选则退回整窗。
    pub(super) fn apply_cached_at(&mut self, x: i32, y: i32) -> CacheHit {
        let Some(win) = self.window.filter(|_| self.hwnd != 0) else {
            return CacheHit::default();
        };
        let hits = self.cache.hit(self.hwnd, win, x, y);
        let deepest = hits.first().copied();
        if hits.is_empty() {
            let shown = self.target_candidate();
            if shown.is_some_and(|r| !r.contains(x, y)) {
                self.levels.clear();
                return CacheHit {
                    target: (shown != Some(win)).then_some(win),
                    deepest: None,
                };
            }
            return CacheHit::default();
        }
        if self.levels.matches(&hits) {
            return CacheHit { target: None, deepest };
        }
        let target = self.levels.set(hits).filter(|t| self.target_candidate() != Some(*t));
        CacheHit { target, deepest }
    }

    /// 决定是否需要向 worker 发异步请求（快照或深层补钻）。
    pub(super) fn needed_request(
        &self,
        hwnd: isize,
        frame: SelRect,
        x: i32,
        y: i32,
        deepest: Option<SelRect>,
    ) -> Option<RequestMode> {
        self.cache.needed_request(hwnd, frame, x, y, deepest, REQUERY_STEP)
    }

    /// 清除当前窗口的已钻坐标，促使 `Tab` 重新开启控件捕捉时允许原地补钻一次。
    pub(super) fn invalidate_query(&mut self) {
        if self.hwnd != 0 {
            self.cache.clear_drilled(self.hwnd);
        }
    }

    /// 退出控件下钻、回到当前整窗一档（`Tab` 关闭控件级捕捉时用，保留空间缓存）。
    pub(super) fn reset_to_window(&mut self) -> Option<SelRect> {
        self.levels.clear();
        self.last_climb = None;
        self.anim = None;
        self.window
    }

    /// 直接换显示矩形（不做动画）。
    pub(super) fn set_candidate(&mut self, rect: SelRect) {
        self.candidate = Some(rect);
        self.anim = None;
    }

    /// 开始向 `target` 过渡：动画中途换目标时从当前显示位置接着走，保持连续。
    pub(super) fn start_anim(&mut self, target: SelRect) {
        let from = self.candidate.unwrap_or(target);
        self.anim = Some(anim::Anim::new(from, target));
    }

    /// 推一帧：返回 `(上一帧显示, 这一帧显示, 是否结束)`；没在过渡时返回 `None`。
    pub(super) fn anim_tick(&mut self) -> Option<(SelRect, SelRect, bool)> {
        let anim = self.anim.as_mut()?;
        let (prev, next, done) = anim.advance();
        self.candidate = Some(next);
        if done {
            self.anim = None;
        }
        Some((prev, next, done))
    }

    /// 立即结束过渡（按下取候选前必须调，否则会选中中间尺寸）。
    pub(super) fn finish_anim(&mut self) {
        if let Some(anim) = self.anim.take() {
            self.candidate = Some(anim.target());
        }
    }

    /// 滚轮爬层级：`up` 为往父级（更粗），否则往更深。返回新目标，到顶/到底返回 `None`。
    #[cfg(test)]
    pub(super) fn climb(&mut self, up: bool) -> Option<SelRect> {
        self.levels.climb(up, self.window)
    }

    /// 带时间节流的滚轮爬层级：`min_interval` 内重复滚轮事件仅消费而不连跳多级。
    pub(super) fn climb_throttled(&mut self, up: bool, now: Instant, min_interval: Duration) -> ClimbOutcome {
        if self.levels.is_empty() {
            return ClimbOutcome::Ignored;
        }
        if self
            .last_climb
            .is_some_and(|prev| now.saturating_duration_since(prev) < min_interval)
        {
            return ClimbOutcome::Throttled;
        }
        match self.levels.climb(up, self.window) {
            Some(target) => {
                self.last_climb = Some(now);
                ClimbOutcome::Moved(target)
            }
            None => ClimbOutcome::Ignored,
        }
    }

    /// 清空当前候选并返回 `(旧候选, 旧窗口)`；保留空间缓存供本次会话再次悬停秒级命中。
    pub(super) fn clear(&mut self) -> (Option<SelRect>, Option<SelRect>) {
        self.hwnd = 0;
        self.prev_window = None;
        self.levels.clear();
        self.last_climb = None;
        self.anim = None;
        (self.candidate.take(), self.window.take())
    }
}

/// 候选的尺寸提示矩形：与选区共用避让规则，再夹回屏幕内。
pub(super) fn candidate_text_rect(rect: SelRect, vw: i32, vh: i32, ui: Ui) -> SelRect {
    let mut r = text_rect(rect, vw, vh, 0, ui);
    let lo = 2;
    let hi = (vh - r.h - 2).max(lo);
    r.y = r.y.clamp(lo, hi);
    r
}

impl super::Overlay {
    /// 吸附是否生效：套索与多边形阶段停用窗口吸附；多窗口阶段始终启用整窗吸附；
    /// 默认矩形阶段保持原有设置与状态条件不变。
    pub(super) fn snap_enabled(&self) -> bool {
        if self.history_idx.is_some() || self.locked_selection || self.selection.is_some() || self.drag.is_some() {
            return false;
        }
        match self.capture_mode {
            super::irregular::CaptureMode::Rect => self.window_snap,
            super::irregular::CaptureMode::MultiWindow => true,
            super::irregular::CaptureMode::Freehand | super::irregular::CaptureMode::Polygon => false,
        }
    }

    /// 鼠标移动时更新候选：先用缓存 0.01ms 命中，再按需异步补抓。
    pub(in crate::overlay) fn update_snap(&mut self, x: i32, y: i32) {
        self.apply_snap(x, y, true);
    }

    /// 切换回支持窗口吸附的模式后按当前光标即时刷新一次候选。
    pub(super) fn update_snap_at_cursor(&mut self) {
        let mut p = POINT::default();
        if unsafe { GetCursorPos(&mut p) }.is_err() {
            return;
        }
        let (ox, oy) = (self.capture.origin_x, self.capture.origin_y);
        self.apply_snap(p.x - ox, p.y - oy, true);
    }

    /// 按画布坐标 `(x, y)` 即时查询顶层窗口句柄与裁剪后的画布矩形（多窗口点击兜底）。
    pub(super) fn window_at_canvas(&self, x: i32, y: i32) -> Option<(isize, SelRect)> {
        if self.history_idx.is_some() {
            return None;
        }
        let (ox, oy) = (self.capture.origin_x, self.capture.origin_y);
        let size = (self.display.width() as i32, self.display.height() as i32);
        hit::window_at(self.hwnd, x + ox, y + oy, (ox, oy), size)
    }

    /// 覆盖层显示前先把光标下的窗口候选画进 `display`（不上屏），避免首帧闪一帧全暗。
    pub(super) fn prime_snap_at_cursor(&mut self) {
        let mut p = POINT::default();
        if unsafe { GetCursorPos(&mut p) }.is_err() {
            return;
        }
        let (ox, oy) = (self.capture.origin_x, self.capture.origin_y);
        self.apply_snap(p.x - ox, p.y - oy, false);
    }

    /// `present` 为假时只改 `display` 不上屏（供显示前首帧准备用）。
    fn apply_snap(&mut self, x: i32, y: i32, present: bool) {
        if !self.snap_enabled() {
            if present {
                self.drop_snap();
            }
            return;
        }
        if self.snap.pending.is_some() {
            if super::wndproc::lbutton_down() {
                return;
            }
            self.snap.pending = None;
        }
        let (ox, oy) = (self.capture.origin_x, self.capture.origin_y);
        let size = (self.display.width() as i32, self.display.height() as i32);
        let allow_controls = self.control_snap && self.capture_mode == super::irregular::CaptureMode::Rect;
        match hit::window_at(self.hwnd, x + ox, y + oy, (ox, oy), size) {
            Some((hwnd, rect)) => {
                let window_changed = self.snap.hwnd() != hwnd || self.snap.window() != Some(rect);
                if window_changed {
                    self.snap.begin_window(hwnd, rect);
                }
                if allow_controls {
                    let hit = self.snap.apply_cached_at(x, y);
                    if let Some(target) = hit.target {
                        self.snap_to(target, present);
                    } else if window_changed {
                        self.snap_to(rect, present);
                    }
                    if present {
                        self.maybe_request_controls(hwnd, x, y, rect, hit.deepest);
                    }
                } else if window_changed {
                    self.snap_to(rect, present);
                }
            }
            None if present => self.drop_snap(),
            None => {}
        }
    }

    /// 清空候选（停掉过渡定时器，连同旧候选与窗口半亮区一起重绘）。
    pub(in crate::overlay) fn drop_snap(&mut self) {
        anim::arm_timer(self.hwnd, false);
        let (old, window) = self.snap.clear();
        self.repaint_snap(old, None, [window, None], true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, w: i32, h: i32) -> SelRect {
        SelRect { x, y, w, h }
    }

    /// 缓存命中与滚轮爬层级协同：秒命中、爬层微移保档、换控件即切、移到空白退回整窗、动画不重启。
    #[test]
    fn cached_hit_respects_climb_and_anim_target() {
        let win = rect(0, 0, 800, 600);
        let toolbar = rect(0, 0, 800, 48);
        let btn_a = rect(10, 8, 60, 32);
        let btn_b = rect(90, 8, 60, 32);

        let mut s = Snap::default();
        s.begin_window(7, win);
        s.set_candidate(win);
        s.merge_cache(7, win, vec![toolbar, btn_a, btn_b], true, Some((20, 20)));

        let hit = s.apply_cached_at(20, 20);
        assert_eq!(hit.target, Some(btn_a));
        assert_eq!(hit.deepest, Some(btn_a));
        s.start_anim(btn_a);
        assert_eq!(s.apply_cached_at(25, 22).target, None, "同层级动画中不应重启");
        s.finish_anim();

        assert_eq!(s.climb(true), Some(toolbar));
        s.set_candidate(toolbar);
        assert_eq!(s.apply_cached_at(30, 22).target, None, "滚轮爬层后同栈内微移应保持档位");

        assert_eq!(s.apply_cached_at(100, 20).target, Some(btn_b));
        s.set_candidate(btn_b);

        let empty_hit = s.apply_cached_at(400, 400);
        assert_eq!(empty_hit.target, Some(win));
        assert_eq!(empty_hit.deepest, None);
    }

    /// 三档亮度：只有控件比整窗细才回贴原图成全亮；整窗一档留在半亮。
    #[test]
    fn only_control_level_is_finer_than_window() {
        let win = rect(0, 0, 400, 300);
        let control = rect(8, 8, 40, 20);
        let mut s = Snap::default();
        s.begin_window(7, win);
        s.set_candidate(win);
        assert!(!s.is_finer_than_window(), "刚换上窗口只有整窗一档（半亮）");

        s.merge_cache(7, win, vec![control], true, None);
        let target = s.apply_cached_at(16, 14).target.expect("应命中控件");
        s.set_candidate(target);
        assert!(s.is_finer_than_window(), "下钻到控件后应回贴原图成全亮");

        assert_eq!(s.climb(true), Some(win));
        s.set_candidate(win);
        assert!(!s.is_finer_than_window(), "爬回整窗必须回到半亮");
    }

    /// 换窗口与清空候选：交出旧窗口整块重绘，并保留空间缓存供再次悬停秒命中。
    #[test]
    fn window_changes_hand_back_old_window_and_keep_cache() {
        let a = rect(0, 0, 400, 300);
        let b = rect(100, 100, 600, 400);
        let btn_a = rect(10, 10, 50, 24);
        let mut s = Snap::default();
        s.begin_window(1, a);
        s.set_candidate(a);
        s.merge_cache(1, a, vec![btn_a], true, None);
        assert_eq!(s.take_prev_window(), None, "首次没有旧窗口要重绘");

        s.begin_window(2, b);
        s.set_candidate(b);
        assert_eq!(s.take_prev_window(), Some(a), "换窗口要把旧窗口整块改回暗");
        assert_eq!(s.take_prev_window(), None, "取过一次就清掉，不重复重绘");

        let (cand, win) = s.clear();
        assert_eq!(cand, Some(b), "清空时返回旧候选");
        assert_eq!(win, Some(b), "清空时返回旧窗口");
        assert_eq!(s.take_prev_window(), None, "`clear` 后不应再留下旧窗口");

        s.begin_window(1, a);
        assert_eq!(s.apply_cached_at(20, 20).target, Some(btn_a));
    }

    /// 候选尺寸提示：贴底的整屏候选不能把提示画到屏幕外。
    #[test]
    fn candidate_hint_stays_on_screen() {
        let ui = Ui::from_scale(1.0);
        let (vw, vh) = (1920, 1080);

        let full = rect(0, 0, vw, vh);
        let r = candidate_text_rect(full, vw, vh, ui);
        assert!(r.y >= 0 && r.y + r.h <= vh, "提示应留在屏内：{r:?}");
        assert_eq!(r.x, text_rect(full, vw, vh, 0, ui).x, "横向沿用 `text_rect` 规则");

        let win = rect(200, 200, 600, 400);
        let r = candidate_text_rect(win, vw, vh, ui);
        assert_eq!(r, text_rect(win, vw, vh, 0, ui), "放得下时不应改动位置");
        assert!(r.y + r.h <= win.y, "上方放得下时提示应在窗口上方：{r:?}");
    }

    /// `Tab` 开关控件捕捉：`reset_to_window` 清层级回整窗但保留缓存，`invalidate_query` 允许原地补钻。
    #[test]
    fn tab_toggle_resets_levels_and_retriggers_drill() {
        let win = rect(0, 0, 800, 600);
        let panel = rect(20, 20, 400, 300);
        let mut s = Snap::default();
        s.begin_window(7, win);
        s.merge_cache(7, win, vec![panel], true, Some((100, 100)));

        let hit = s.apply_cached_at(100, 100);
        assert_eq!(hit.target, Some(panel));
        s.set_candidate(panel);
        assert_eq!(
            s.needed_request(7, win, 100, 100, hit.deepest),
            None,
            "原地已钻过不应重复请求"
        );

        assert_eq!(s.reset_to_window(), Some(win), "关闭控件捕捉应返回整窗矩形");
        assert!(s.climb(true).is_none(), "层级应已清空");
        s.set_candidate(win);

        s.invalidate_query();
        let rehit = s.apply_cached_at(100, 100);
        assert_eq!(rehit.target, Some(panel));
        assert_eq!(
            s.needed_request(7, win, 100, 100, rehit.deepest),
            Some(RequestMode::DrillOnly)
        );
    }

    /// 滚轮爬层级 45ms 节流：高速滚轮或触控板在窗口内不连跳层级，满 45ms 后恢复步进，换窗重置节流。
    #[test]
    fn climb_throttled_limits_burst_wheel_events_to_45ms_window() {
        let win = rect(0, 0, 800, 600);
        let toolbar = rect(0, 0, 800, 48);
        let btn = rect(10, 8, 60, 32);
        let interval = Duration::from_millis(45);
        let t0 = Instant::now();

        let mut s = Snap::default();
        s.begin_window(7, win);
        s.merge_cache(7, win, vec![toolbar, btn], true, Some((20, 20)));
        assert_eq!(s.apply_cached_at(20, 20).target, Some(btn));

        assert_eq!(s.climb_throttled(true, t0, interval), ClimbOutcome::Moved(toolbar));
        assert_eq!(
            s.climb_throttled(true, t0 + Duration::from_millis(20), interval),
            ClimbOutcome::Throttled
        );
        assert_eq!(
            s.climb_throttled(true, t0 + Duration::from_millis(44), interval),
            ClimbOutcome::Throttled
        );
        assert_eq!(
            s.climb_throttled(true, t0 + Duration::from_millis(45), interval),
            ClimbOutcome::Moved(win)
        );
        // 已到顶且过冷却后返回 Ignored
        assert_eq!(
            s.climb_throttled(true, t0 + Duration::from_millis(100), interval),
            ClimbOutcome::Ignored
        );

        // 切换窗口后节流计时清零，新窗口可立刻响应爬层
        s.begin_window(8, win);
        s.merge_cache(8, win, vec![toolbar, btn], true, Some((20, 20)));
        assert_eq!(s.apply_cached_at(20, 20).target, Some(btn));
        assert_eq!(
            s.climb_throttled(true, t0 + Duration::from_millis(50), interval),
            ClimbOutcome::Moved(toolbar)
        );
    }
}
