// SPDX-License-Identifier: GPL-3.0-only
//! 每窗口空间矩形缓存（二级）：把 UIA 两阶段抓取到的可见元素矩形按 `hwnd` 缓存下来，
//! 鼠标移动时用纯 Rust 在 ~0.01ms 内算出由深到浅的命中层级，实现 60 FPS 零等待吸附。

use std::collections::{HashMap, HashSet};

use super::super::geometry::SelRect;
use super::super::uia::RequestMode;

/// 已完成快照的窗口内，最深命中仍大于此尺寸时才考虑按需补钻深层 DOM/子树。
const DRILL_LARGE_W: i32 = 120;
const DRILL_LARGE_H: i32 = 80;
/// 单个窗口缓存的矩形上限与已钻坐标上限。
const MAX_CACHED_RECTS: usize = 2500;
const MAX_DRILLED_POINTS: usize = 256;

/// 单窗口空间缓存条目（全部为覆盖层坐标）。
struct WindowEntry {
    frame: SelRect,
    rects: Vec<SelRect>,
    seen: HashSet<(i32, i32, i32, i32)>,
    complete: bool,
    drilled: Vec<(i32, i32)>,
}

impl WindowEntry {
    fn new(frame: SelRect) -> Self {
        Self {
            frame,
            rects: Vec::new(),
            seen: HashSet::new(),
            complete: false,
            drilled: Vec::new(),
        }
    }
}

/// 跨窗口复用的空间矩形缓存。
#[derive(Default)]
pub(super) struct WindowCache {
    entries: HashMap<isize, WindowEntry>,
}

impl WindowCache {
    /// 合入来自 worker 的一批矩形；若窗口边框发生变化则重置旧条目。
    pub(super) fn merge(
        &mut self,
        hwnd: isize,
        frame: SelRect,
        rects: Vec<SelRect>,
        is_complete: bool,
        drilled_point: Option<(i32, i32)>,
    ) {
        let entry = self.entries.entry(hwnd).or_insert_with(|| WindowEntry::new(frame));
        if entry.frame != frame {
            *entry = WindowEntry::new(frame);
        }
        for r in rects {
            if entry.rects.len() >= MAX_CACHED_RECTS {
                break;
            }
            if r.w >= 4 && r.h >= 4 && entry.seen.insert((r.x, r.y, r.w, r.h)) {
                entry.rects.push(r);
            }
        }
        entry.complete |= is_complete;
        if let Some(pt) = drilled_point
            && entry.drilled.len() < MAX_DRILLED_POINTS
            && entry
                .drilled
                .iter()
                .all(|&(dx, dy)| (pt.0 - dx).abs() > 4 || (pt.1 - dy).abs() > 4)
        {
            entry.drilled.push(pt);
        }
    }

    /// 纯 Rust 命中查询：找出 `hwnd` 缓存中包含 `(x, y)` 且严格细于 `win_frame` 的全部矩形，
    /// 按面积升序排序并对四边 2px 内近似重复的矩形去重（保留更紧凑的那个），供吸附与滚轮爬层级使用。
    pub(super) fn hit(&self, hwnd: isize, win_frame: SelRect, x: i32, y: i32) -> Vec<SelRect> {
        let Some(entry) = self.entries.get(&hwnd).filter(|e| e.frame == win_frame) else {
            return Vec::new();
        };
        let mut hits: Vec<SelRect> = entry
            .rects
            .iter()
            .copied()
            .filter(|r| r.w >= 4 && r.h >= 4 && r.contains(x, y) && is_finer_than_window(*r, win_frame))
            .collect();
        hits.sort_by_key(|r| {
            let area = r.w as i64 * r.h as i64;
            let perim = r.w as i64 + r.h as i64;
            (area, perim, r.x, r.y)
        });
        let mut deduped: Vec<SelRect> = Vec::with_capacity(hits.len());
        for r in hits {
            if !deduped.iter().any(|kept| near_same_edges(*kept, r)) {
                deduped.push(r);
            }
        }
        deduped
    }

    /// 决定 `(x, y)` 处是否仍需发起异步 UIA 请求：
    /// - 未缓存 / 窗口边框变化 / 整窗快照尚未完成 -> `Some(RequestMode::Snapshot)`
    /// - 已完成快照，但最深命中为空或较大（`> 120x80`）且距离全部已钻点 >= `requery_step` -> `Some(RequestMode::DrillOnly)`
    /// - 否则缓存已足够精细，返回 `None`（零 IPC）
    pub(super) fn needed_request(
        &self,
        hwnd: isize,
        frame: SelRect,
        x: i32,
        y: i32,
        deepest: Option<SelRect>,
        requery_step: i32,
    ) -> Option<RequestMode> {
        let Some(entry) = self.entries.get(&hwnd).filter(|e| e.frame == frame) else {
            return Some(RequestMode::Snapshot);
        };
        if !entry.complete {
            return Some(RequestMode::Snapshot);
        }
        let needs_drill = match deepest {
            None => true,
            Some(r) => r.w > DRILL_LARGE_W && r.h > DRILL_LARGE_H,
        };
        if !needs_drill {
            return None;
        }
        let far_from_drilled = entry
            .drilled
            .iter()
            .all(|&(dx, dy)| (x - dx).abs() >= requery_step || (y - dy).abs() >= requery_step);
        far_from_drilled.then_some(RequestMode::DrillOnly)
    }

    /// 清除指定窗口的已钻坐标记录（`Tab` 重新开启控件捕捉时允许在原地补钻一次，已缓存矩形保留）。
    pub(super) fn clear_drilled(&mut self, hwnd: isize) {
        if let Some(entry) = self.entries.get_mut(&hwnd) {
            entry.drilled.clear();
        }
    }
}

/// 是否严格细于整窗（宽或高相差超过 4px）。
fn is_finer_than_window(r: SelRect, win: SelRect) -> bool {
    (r.w - win.w).abs() > 4 || (r.h - win.h).abs() > 4
}

/// 四条边是否都在 2px 以内（视为同一视觉容器，滚轮爬层级时避免原地踏步）。
fn near_same_edges(a: SelRect, b: SelRect) -> bool {
    (a.x - b.x).abs() <= 2
        && (a.y - b.y).abs() <= 2
        && ((a.x + a.w) - (b.x + b.w)).abs() <= 2
        && ((a.y + a.h) - (b.y + b.h)).abs() <= 2
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, w: i32, h: i32) -> SelRect {
        SelRect { x, y, w, h }
    }

    /// 命中排序与整窗过滤：按面积升序返回，排除与整窗差距 <= 4px 的包装层。
    #[test]
    fn hit_sorts_by_area_and_excludes_near_frame() {
        let win = rect(0, 0, 1000, 800);
        let wrapper = rect(1, 1, 998, 798);
        let panel = rect(10, 10, 400, 300);
        let btn = rect(20, 20, 80, 32);
        let other = rect(600, 500, 80, 32);

        let mut cache = WindowCache::default();
        cache.merge(7, win, vec![wrapper, panel, btn, other], true, Some((30, 30)));

        assert_eq!(cache.hit(7, win, 30, 30), vec![btn, panel]);
        assert_eq!(cache.hit(7, win, 610, 510), vec![other]);
        assert!(cache.hit(7, win, 900, 700).is_empty());
    }

    /// 四边 2px 内近似重复矩形应合并为更紧凑的一个，3px 以上差异保留为独立档位。
    #[test]
    fn hit_deduplicates_near_identical_edges() {
        let win = rect(0, 0, 1000, 800);
        let inner = rect(20, 20, 100, 40);
        let near = rect(19, 19, 102, 42);
        let outer = rect(10, 10, 120, 60);

        let mut cache = WindowCache::default();
        cache.merge(1, win, vec![near, outer, inner], true, None);

        assert_eq!(cache.hit(1, win, 50, 35), vec![inner, outer]);
    }

    /// 两阶段合入与窗口移动失效：阶段 1 + 阶段 2 合并去重；边框变化后重置旧缓存。
    #[test]
    fn merge_accumulates_two_phases_and_resets_on_frame_change() {
        let win = rect(0, 0, 800, 600);
        let a = rect(10, 10, 50, 30);
        let b = rect(100, 10, 50, 30);

        let mut cache = WindowCache::default();
        cache.merge(5, win, vec![a], false, Some((20, 20)));
        assert_eq!(
            cache.needed_request(5, win, 20, 20, Some(a), 24),
            Some(RequestMode::Snapshot),
            "阶段 1 后尚未完整，仍属于 Snapshot 态"
        );

        cache.merge(5, win, vec![a, b], true, None);
        assert_eq!(cache.hit(5, win, 20, 20), vec![a]);
        assert_eq!(cache.hit(5, win, 110, 20), vec![b]);
        assert_eq!(cache.needed_request(5, win, 20, 20, Some(a), 24), None);

        // 窗口移动后旧缓存失效
        let moved = rect(50, 50, 800, 600);
        assert!(cache.hit(5, moved, 20, 20).is_empty());
        assert_eq!(
            cache.needed_request(5, moved, 60, 60, None, 24),
            Some(RequestMode::Snapshot)
        );
    }

    /// 异步请求决策：未缓存 Snapshot、完成且命中细控件零请求、完成且大区域按步长 DrillOnly。
    #[test]
    fn needed_request_snapshot_vs_drill_vs_cached() {
        let win = rect(0, 0, 1000, 800);
        let small = rect(20, 20, 80, 30);
        let large = rect(100, 100, 500, 400);

        let mut cache = WindowCache::default();
        assert_eq!(
            cache.needed_request(9, win, 50, 50, None, 24),
            Some(RequestMode::Snapshot)
        );

        cache.merge(9, win, vec![small, large], true, Some((200, 200)));
        // 细控件无需补钻
        assert_eq!(cache.needed_request(9, win, 30, 30, Some(small), 24), None);
        // 大区域靠近已钻点不重复补钻
        assert_eq!(cache.needed_request(9, win, 210, 210, Some(large), 24), None);
        // 大区域远离已钻点（>= 24px）触发 DrillOnly
        assert_eq!(
            cache.needed_request(9, win, 230, 200, Some(large), 24),
            Some(RequestMode::DrillOnly)
        );
        // 空白处远离已钻点也触发 DrillOnly
        assert_eq!(
            cache.needed_request(9, win, 800, 700, None, 24),
            Some(RequestMode::DrillOnly)
        );
    }
}
