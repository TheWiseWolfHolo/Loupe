// SPDX-License-Identifier: GPL-3.0-only
//! 快速选区键：**全屏**（默认 F）与**上次区域**（默认 R）。
//!
//! 两者都只在「当前还没有选区」时生效 —— 已经有选区（尤其已经画了标注）时按下去什么
//! 也不做，避免误按把正在编辑的内容换掉。贴图编辑模式（选区锁定）同理不生效。
//!
//! 全屏取**光标所在显示器**的整屏矩形（`rcMonitor`，含任务栏）：覆盖层铺满整个虚拟屏，
//! 多显示器下要的是「鼠标在哪块屏就框哪块屏」。
//!
//! 上次区域记在进程内（`LAST_AREA`），只记用户自己确定的选区（手框松手、窗口吸附单击），
//! **不记** F / R 自己产生的选区 —— 否则按一次全屏就把上次手框的位置盖掉，R 再也回不去。
//! 恢复时与当前虚拟屏求交：显示器被拔掉 / 分辨率改了自动裁小，交集为空则静默不响应。

use std::collections::VecDeque;
use std::sync::Mutex;
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint};
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

use super::Overlay;
use super::geometry::SelRect;
use super::interaction::Phase;

/// 多区域历史环形缓冲容量（默认 20 条，支持 `R` / `Shift+R` 前后循环）。
pub(super) const MAX_REGION_HISTORY: usize = 20;

/// 本次运行记住的最近选区历史（**屏幕坐标** `(x, y, w, h)`，索引 0 为最新）。
static AREA_HISTORY: Mutex<VecDeque<(i32, i32, i32, i32)>> = Mutex::new(VecDeque::new());

/// 记住一块选区（屏幕坐标）。**只**由「手框松手 / 窗口吸附单击」两条路径调用。
pub(in crate::overlay) fn remember(x: i32, y: i32, w: i32, h: i32) {
    // 退化矩形没有复用价值（1×1 的误触），直接忽略
    if w <= 0 || h <= 0 {
        return;
    }
    if let Ok(mut hist) = AREA_HISTORY.lock() {
        let entry = (x, y, w, h);
        // 与最新一条相同时不重复入队
        if hist.front() == Some(&entry) {
            return;
        }
        // 已存在同矩形时提升到队首
        if let Some(pos) = hist.iter().position(|&r| r == entry) {
            hist.remove(pos);
        }
        hist.push_front(entry);
        while hist.len() > MAX_REGION_HISTORY {
            hist.pop_back();
        }
    }
}

/// 取出最近一条选区（屏幕坐标，兼容单测）。
#[cfg(test)]
fn last_area() -> Option<(i32, i32, i32, i32)> {
    AREA_HISTORY.lock().ok().and_then(|hist| hist.front().copied())
}

/// 读取当前历史选区快照（屏幕坐标，索引 0 最新）。
fn area_history_snapshot() -> Vec<(i32, i32, i32, i32)> {
    AREA_HISTORY
        .lock()
        .map(|h| h.iter().copied().collect())
        .unwrap_or_default()
}

/// 计算多区域历史循环后的下一个索引：`back = true`（`R`）向更旧翻，`back = false`（`Shift+R`）向更新翻。
pub(super) fn next_region_index(current: Option<usize>, len: usize, back: bool) -> Option<usize> {
    if len == 0 {
        return None;
    }
    match (current, back) {
        (None, true) => Some(0),
        (None, false) => Some(len - 1),
        (Some(i), true) => Some((i + 1) % len),
        (Some(i), false) => Some((i + len - 1) % len),
    }
}

/// 光标所在显示器的整屏矩形（屏幕坐标，含任务栏）。
fn monitor_rect_at_cursor() -> Option<(i32, i32, i32, i32)> {
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_err() {
            return None;
        }
        let monitor = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        let r = info.rcMonitor;
        Some((r.left, r.top, r.right - r.left, r.bottom - r.top))
    }
}

/// 屏幕矩形 → 画布选区：与画布求交（显示器拔掉 / 分辨率改了自动裁小），
/// 完全落在画布外时返回 `None`（调用方静默不响应）。
fn clip_to_canvas(rect: (i32, i32, i32, i32), origin: (i32, i32), vw: i32, vh: i32) -> Option<SelRect> {
    let (x, y, w, h) = rect;
    let x0 = x.max(origin.0);
    let y0 = y.max(origin.1);
    let x1 = (x + w).min(origin.0 + vw);
    let y1 = (y + h).min(origin.1 + vh);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    Some(SelRect {
        x: x0 - origin.0,
        y: y0 - origin.1,
        w: x1 - x0,
        h: y1 - y0,
    })
}

/// 计算全屏选区的下一个目标矩形（纯函数，便于单测）：
/// - 当前无选区 → 光标所在显示器整屏（若取不到显示器则回退虚拟全屏）；
/// - 当前选区已等于当前显示器整屏、且允许扩选（`Ctrl+A`）且虚拟屏更大（多显示器）→ 扩到整个虚拟屏；
/// - 其余情况不改动（返回 `None`）。
fn next_fullscreen_rect(
    current: Option<SelRect>,
    monitor: Option<SelRect>,
    vw: i32,
    vh: i32,
    allow_expand: bool,
) -> Option<SelRect> {
    if vw <= 0 || vh <= 0 {
        return None;
    }
    let virtual_full = SelRect {
        x: 0,
        y: 0,
        w: vw,
        h: vh,
    };
    match current {
        None => monitor.or(Some(virtual_full)),
        Some(cur) if allow_expand => {
            if monitor == Some(cur) && cur != virtual_full {
                Some(virtual_full)
            } else {
                None
            }
        }
        Some(_) => None,
    }
}

impl Overlay {
    /// 记住一块选区（画布坐标）作为「上次区域」：手框 / 移动 / 手柄缩放的松手
    /// 与窗口吸附单击两条路径调用。**F / R 自己产生的选区不调它**（见模块文档）。
    pub(super) fn remember_selection(&self, sel: SelRect) {
        if self.private || self.agent_pick.is_some() || self.history_idx.is_some() {
            return;
        }
        let (sx, sy) = super::annotate::to_screen(sel, self.capture.origin_x, self.capture.origin_y);
        remember(sx, sy, sel.w, sel.h);
    }

    /// 全屏键（默认 F）：光标所在显示器的整屏作为选区（仅无选区时生效）。
    pub(super) fn on_select_fullscreen(&mut self) {
        self.select_fullscreen_inner(false);
    }

    /// `Ctrl+A` 全屏选区（PixPin 两段式）：
    /// 首次选中光标所在显示器整屏；若当前选区已是该显示器整屏且存在多显示器，再按一次扩到整个虚拟屏。
    pub(super) fn on_select_all(&mut self) {
        self.select_fullscreen_inner(true);
    }

    fn select_fullscreen_inner(&mut self, allow_expand: bool) {
        if self.locked_selection {
            return;
        }
        let (vw, vh) = (self.canvas_w(), self.canvas_h());
        let mon_sel = monitor_rect_at_cursor().and_then(|m| clip_to_canvas(m, self.canvas_origin(), vw, vh));
        if let Some(sel) = next_fullscreen_rect(self.selection, mon_sel, vw, vh, allow_expand) {
            self.apply_quick_selection(sel);
        }
    }

    /// 上次区域键（默认 `R` 向更旧循环，配合 `Shift+R` 向更新循环，最多 20 条）。
    pub(super) fn on_select_last_area(&mut self) {
        self.cycle_region_history(true);
    }

    /// 多区域历史循环（`R` = 向更旧回溯，`Shift+R` = 向更新前进）。
    /// 无选区时恢复最新一条；若当前选区本身由区域历史激活且尚未画标注，则继续循环切换。
    pub(super) fn cycle_region_history(&mut self, back: bool) {
        if self.locked_selection {
            return;
        }
        let allow = self.selection.is_none() || (self.region_hist_idx.is_some() && self.doc.is_empty());
        if !allow {
            return;
        }
        let snapshot = area_history_snapshot();
        if snapshot.is_empty() {
            return;
        }
        let origin = self.canvas_origin();
        let (vw, vh) = (self.canvas_w(), self.canvas_h());
        let mut idx = self.region_hist_idx;
        for _ in 0..snapshot.len() {
            let Some(next) = next_region_index(idx, snapshot.len(), back) else {
                return;
            };
            idx = Some(next);
            if let Some(sel) = clip_to_canvas(snapshot[next], origin, vw, vh) {
                self.region_hist_idx = Some(next);
                self.apply_quick_selection(sel);
                if snapshot.len() > 1 {
                    self.show_notice_toast(&format!("历史选区 {}/{}", next + 1, snapshot.len()));
                }
                return;
            }
        }
    }

    /// 画布原点（虚拟屏左上角，屏幕坐标）。
    fn canvas_origin(&self) -> (i32, i32) {
        (self.capture.origin_x, self.capture.origin_y)
    }

    fn canvas_w(&self) -> i32 {
        self.display.width() as i32
    }

    fn canvas_h(&self) -> i32 {
        self.display.height() as i32
    }

    /// 把程序算出的选区落到界面上：与窗口吸附单击同一条确认路径
    /// （清候选 → 进调整态 → 建选区 → 把窗口那半亮区重绘回暗图）。
    /// 不走「记住上次区域」那条路径（见模块文档）。
    pub(super) fn apply_quick_selection(&mut self, sel: SelRect) {
        // 候选矩形随后的 `set_selection` 会覆盖重绘；窗口那一块（半亮区）不在选区脏区里，
        // 必须单独重绘，否则标题栏 / 状态栏会一直是半亮（三档亮度）。
        let (candidate, window) = self.snap.clear();
        // 与窗口吸附单击一致：此后的双击就是「双击选区空白」的完成动作
        self.down_started_draw = true;
        self.set_selected(None);
        self.phase = Phase::Adjusting;
        self.hide_magnifier();
        self.set_selection(Some(sel));
        self.repaint_snap(candidate, None, [window, None], true);
        self.apply_cursor_now(self.hwnd);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 进程级历史环形缓冲的单测互斥锁，避免并行测试互相污染全局历史。
    static HISTORY_TEST_GUARD: Mutex<()> = Mutex::new(());

    fn sel(x: i32, y: i32, w: i32, h: i32) -> SelRect {
        SelRect { x, y, w, h }
    }

    /// 记忆只按屏幕坐标原样存，取回复用；退化矩形不入库。
    #[test]
    fn remembered_area_round_trips() {
        let _guard = HISTORY_TEST_GUARD.lock().unwrap();
        remember(-1200, 80, 800, 600);
        assert_eq!(last_area(), Some((-1200, 80, 800, 600)));
        remember(0, 0, 0, 600);
        assert_eq!(last_area(), Some((-1200, 80, 800, 600)), "零宽矩形不应覆盖记忆");
        remember(10, 10, 200, 100);
        assert_eq!(last_area(), Some((10, 10, 200, 100)), "后来的记忆应覆盖旧的");
    }

    /// 求交：完全在内 → 只平移到画布坐标；跨边界 → 裁小；完全在外 → None。
    #[test]
    fn clip_to_canvas_intersects_with_virtual_screen() {
        // 副屏在左侧：虚拟屏原点为负，画布 (0,0) 对应屏幕 (-1920, 0)
        let origin = (-1920, 0);
        let (vw, vh) = (3840, 1080);
        assert_eq!(
            clip_to_canvas((-1920, 0, 1920, 1080), origin, vw, vh),
            Some(sel(0, 0, 1920, 1080)),
            "整块副屏应原样换算"
        );
        assert_eq!(
            clip_to_canvas((1700, 100, 400, 400), origin, vw, vh),
            Some(sel(3620, 100, 220, 400)),
            "跨到虚拟屏右边界时应裁小（屏幕 x=1920 对应画布 x=3840）"
        );
        assert_eq!(
            clip_to_canvas((5000, 0, 100, 100), origin, vw, vh),
            None,
            "完全在虚拟屏之外（显示器已被拔掉）应无结果"
        );
        assert_eq!(
            clip_to_canvas((-4000, 0, 1920, 1080), origin, vw, vh),
            None,
            "整块屏都在虚拟屏左侧之外（交集为空）应无结果"
        );
    }

    /// `Ctrl+A` 两段式全屏（PixPin 习惯）：首次选中当前屏，再按一次扩到全部虚拟屏；
    /// 单显示器或已有自定义局部选区时不误改。
    #[test]
    fn ctrl_a_expands_from_current_monitor_to_virtual_screen() {
        let mon = sel(0, 0, 1920, 1080);
        let full = sel(0, 0, 3840, 1080);
        // 首次 Ctrl+A：无选区 → 当前显示器
        assert_eq!(next_fullscreen_rect(None, Some(mon), 3840, 1080, true), Some(mon));
        // 第二次 Ctrl+A：已选当前显示器 → 扩到全部虚拟屏
        assert_eq!(next_fullscreen_rect(Some(mon), Some(mon), 3840, 1080, true), Some(full));
        // 第三次 Ctrl+A：已是全部虚拟屏 → 无变化
        assert_eq!(next_fullscreen_rect(Some(full), Some(mon), 3840, 1080, true), None);
        // 单显示器：当前显示器即全部虚拟屏 → 不重复触发
        assert_eq!(next_fullscreen_rect(Some(mon), Some(mon), 1920, 1080, true), None);
        // 已有手工局部选区：不覆盖
        let custom = sel(100, 100, 400, 300);
        assert_eq!(next_fullscreen_rect(Some(custom), Some(mon), 3840, 1080, true), None);
        // 普通 F 键（allow_expand = false）：已有选区时不扩选
        assert_eq!(next_fullscreen_rect(Some(mon), Some(mon), 3840, 1080, false), None);
    }

    /// 多区域历史环形缓冲：最多保留 20 条，且 `R` / `Shift+R` 索引循环正确。
    #[test]
    fn region_history_caps_at_20_and_cycles_both_ways() {
        let _guard = HISTORY_TEST_GUARD.lock().unwrap();
        for i in 1..=25i32 {
            remember(i * 10, i * 5, 100 + i, 80 + i);
        }
        let snap = area_history_snapshot();
        assert_eq!(snap.len(), MAX_REGION_HISTORY, "多区域历史上限应为 20 条");
        assert_eq!(snap[0], (250, 125, 125, 105), "最新一条应在索引 0");
        assert_eq!(snap[19], (60, 30, 106, 86), "第 20 条应为第 6 次入队记录");

        // R (back=true): None -> 0 -> 1 -> 2 -> 0
        assert_eq!(next_region_index(None, 3, true), Some(0));
        assert_eq!(next_region_index(Some(0), 3, true), Some(1));
        assert_eq!(next_region_index(Some(2), 3, true), Some(0));
        // Shift+R (back=false): None -> 2, 1 -> 0 -> 2
        assert_eq!(next_region_index(None, 3, false), Some(2));
        assert_eq!(next_region_index(Some(1), 3, false), Some(0));
        assert_eq!(next_region_index(Some(0), 3, false), Some(2));
        assert_eq!(next_region_index(None, 0, true), None);
    }
}
