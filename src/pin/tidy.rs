// SPDX-License-Identifier: GPL-3.0-only
//! 多贴图散开整理（货架装箱纯布局引擎）与一键还原整理前位置快照。

use std::sync::Mutex;

/// 整理前各贴图窗口位置快照：`(hwnd_raw, old_x, old_y)`。
static PREV_TIDY_POSITIONS: Mutex<Vec<(isize, i32, i32)>> = Mutex::new(Vec::new());

/// 保存整理前的贴图坐标快照（覆盖上一次快照，供「还原整理前位置」一键撤销）。
pub fn save_snapshot(positions: Vec<(isize, i32, i32)>) {
    *PREV_TIDY_POSITIONS.lock().unwrap_or_else(|e| e.into_inner()) = positions;
}

/// 取出并清空已保存的整理前坐标快照。
pub fn take_snapshot() -> Vec<(isize, i32, i32)> {
    let mut guard = PREV_TIDY_POSITIONS.lock().unwrap_or_else(|e| e.into_inner());
    std::mem::take(&mut *guard)
}

/// 当前是否存在可还原的整理前位置快照。
pub fn has_snapshot() -> bool {
    !PREV_TIDY_POSITIONS.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
}

/// 窗口销毁时从快照中移除对应句柄，避免全部贴图已关却仍显示还原入口。
pub fn remove_from_snapshot(hwnd_raw: isize) {
    PREV_TIDY_POSITIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|&(h, _, _)| h != hwnd_raw);
}

/// 货架装箱纯布局引擎：将若干可见未锁定贴图 `(id, w, h)` 散开排入目标显示器工作区
/// `work_area = (left, top, right, bottom)`，四周留白 `margin`、相邻间距 `gap`。
///
/// 布局规则：
/// - 按高度降序做首次适应水平货架装箱，同行满足 `x + w <= right - margin`，超出则另起新行；
/// - 每行存在水平余量时自动水平居中，行间推进 `y += shelf_h + gap`；
/// - 竖向超出工作区时回绕到顶部错开带，并把全部坐标钳制在 `work_area` 内，确保 10 张以上贴图也不会掉出屏幕。
pub fn compute_tidy_layout(
    items: &[(usize, i32, i32)],
    work_area: (i32, i32, i32, i32),
    margin: i32,
    gap: i32,
) -> Vec<(usize, i32, i32)> {
    if items.is_empty() {
        return Vec::new();
    }

    let margin = margin.max(0);
    let gap = gap.max(0);
    let (left, top, raw_right, raw_bottom) = work_area;
    let right = raw_right.max(left.saturating_add(1));
    let bottom = raw_bottom.max(top.saturating_add(1));

    let inner_left = left.saturating_add(margin).min(right.saturating_sub(1));
    let inner_right = right.saturating_sub(margin).max(inner_left.saturating_add(1));
    let inner_top = top.saturating_add(margin).min(bottom.saturating_sub(1));
    let inner_bottom = bottom.saturating_sub(margin).max(inner_top.saturating_add(1));
    let avail_w = inner_right.saturating_sub(inner_left).max(1);
    let avail_h = inner_bottom.saturating_sub(inner_top).max(1);

    // 高图优先装箱可大幅减少行高浪费，相同尺寸保持原输入次序
    let mut sorted: Vec<(usize, i32, i32, usize)> = items
        .iter()
        .enumerate()
        .map(|(ord, &(id, w, h))| (id, w.max(1), h.max(1), ord))
        .collect();
    sorted.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| b.1.cmp(&a.1)).then_with(|| a.3.cmp(&b.3)));

    struct Shelf {
        items: Vec<(usize, i32, i32)>,
        width: i32,
        height: i32,
    }

    let mut shelves: Vec<Shelf> = Vec::new();
    for (id, w, h, _) in sorted {
        if let Some(shelf) = shelves
            .iter_mut()
            .find(|s| s.width.saturating_add(gap).saturating_add(w) <= avail_w)
        {
            shelf.items.push((id, w, h));
            shelf.width = shelf.width.saturating_add(gap).saturating_add(w);
            shelf.height = shelf.height.max(h);
        } else {
            shelves.push(Shelf {
                items: vec![(id, w, h)],
                width: w,
                height: h,
            });
        }
    }

    let mut out = Vec::with_capacity(items.len());
    let mut y = inner_top;
    let mut wrap_pass = 0i32;
    let wrap_step = 28i32;
    let wrap_band = (avail_h / 3).max(1);

    for shelf in shelves {
        if y > inner_top && y.saturating_add(shelf.height) > inner_bottom {
            wrap_pass = wrap_pass.saturating_add(1);
            let stagger = (wrap_pass.saturating_mul(wrap_step)) % wrap_band;
            y = inner_top.saturating_add(stagger);
        }

        let extra_x = avail_w.saturating_sub(shelf.width).max(0);
        let mut cx = inner_left.saturating_add(extra_x / 2);

        for (id, w, h) in shelf.items {
            let max_x = inner_right.saturating_sub(w).max(inner_left);
            let max_y = inner_bottom.saturating_sub(h).max(inner_top);
            let px = cx.clamp(inner_left, max_x);
            let py = y.clamp(inner_top, max_y);
            out.push((id, px, py));
            cx = cx.saturating_add(w).saturating_add(gap);
        }

        y = y.saturating_add(shelf.height).saturating_add(gap);
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex as TestMutex;

    static SNAPSHOT_TEST_LOCK: TestMutex<()> = TestMutex::new(());

    fn assert_all_within_work_area(
        items: &[(usize, i32, i32)],
        placed: &[(usize, i32, i32)],
        work_area: (i32, i32, i32, i32),
        margin: i32,
    ) {
        let dims: HashMap<usize, (i32, i32)> = items.iter().map(|&(id, w, h)| (id, (w, h))).collect();
        assert_eq!(placed.len(), items.len(), "输出数量应与输入一致");
        let (left, top, right, bottom) = work_area;
        let inner_left = left + margin;
        let inner_top = top + margin;
        let inner_right = right - margin;
        let inner_bottom = bottom - margin;
        let avail_w = inner_right - inner_left;
        let avail_h = inner_bottom - inner_top;

        for &(id, x, y) in placed {
            let (w, h) = dims[&id];
            assert!(x >= inner_left, "id={id} x={x} 越过左边界 {inner_left}");
            assert!(y >= inner_top, "id={id} y={y} 越过上边界 {inner_top}");
            if w <= avail_w {
                assert!(x + w <= inner_right, "id={id} 右边界 {} 越过 {inner_right}", x + w);
            }
            if h <= avail_h {
                assert!(y + h <= inner_bottom, "id={id} 下边界 {} 越过 {inner_bottom}", y + h);
            }
        }
    }

    fn assert_zero_overlap(items: &[(usize, i32, i32)], placed: &[(usize, i32, i32)]) {
        let dims: HashMap<usize, (i32, i32)> = items.iter().map(|&(id, w, h)| (id, (w, h))).collect();
        for (i, &(id_a, ax, ay)) in placed.iter().enumerate() {
            let (aw, ah) = dims[&id_a];
            for &(id_b, bx, by) in &placed[i + 1..] {
                let (bw, bh) = dims[&id_b];
                let overlap = ax < bx + bw && bx < ax + aw && ay < by + bh && by < ay + ah;
                assert!(
                    !overlap,
                    "贴图 {id_a} ({ax},{ay},{aw}x{ah}) 与 {id_b} ({bx},{by},{bw}x{bh}) 重叠"
                );
            }
        }
    }

    #[test]
    fn two_pins_center_horizontally_with_zero_overlap() {
        let items = vec![(1, 300, 200), (2, 260, 180)];
        let work = (0, 0, 1920, 1040);
        let placed = compute_tidy_layout(&items, work, 16, 12);

        assert_all_within_work_area(&items, &placed, work, 16);
        assert_zero_overlap(&items, &placed);

        // 单行总宽 = 300 + 12 + 260 = 572，应在 1920 宽工作区内对称居中
        let min_x = placed.iter().map(|p| p.1).min().unwrap();
        let max_r = placed
            .iter()
            .map(|&(id, x, _)| x + items.iter().find(|i| i.0 == id).unwrap().1)
            .max()
            .unwrap();
        let left_space = min_x - work.0;
        let right_space = work.2 - max_r;
        assert!(
            (left_space - right_space).abs() <= 1,
            "单行应水平居中：left={left_space}, right={right_space}"
        );
    }

    #[test]
    fn five_mixed_pins_pack_without_overlap_and_support_negative_monitor() {
        let items = vec![
            (10, 520, 320),
            (11, 240, 160),
            (12, 640, 360),
            (13, 420, 280),
            (14, 300, 220),
        ];
        // 左侧副屏负坐标 rcWork
        let work = (-1920, 0, 0, 1040);
        let placed = compute_tidy_layout(&items, work, 16, 12);

        assert_all_within_work_area(&items, &placed, work, 16);
        assert_zero_overlap(&items, &placed);
    }

    #[test]
    fn twelve_mixed_pins_fit_cleanly_on_1080p_without_overlap() {
        let items = vec![
            (1, 420, 280),
            (2, 360, 240),
            (3, 300, 220),
            (4, 280, 180),
            (5, 440, 260),
            (6, 320, 200),
            (7, 260, 190),
            (8, 380, 250),
            (9, 240, 170),
            (10, 340, 210),
            (11, 290, 160),
            (12, 310, 230),
        ];
        let work = (0, 0, 1920, 1040);
        let placed = compute_tidy_layout(&items, work, 16, 12);

        assert_all_within_work_area(&items, &placed, work, 16);
        assert_zero_overlap(&items, &placed);
    }

    #[test]
    fn overflow_clamps_every_pin_inside_work_area() {
        // 12 张大尺寸贴图塞入紧凑工作区，触发竖向回绕与边界钳制
        let items: Vec<(usize, i32, i32)> = (0..12)
            .map(|i| (i, 320 + (i as i32 % 3) * 60, 240 + (i as i32 % 2) * 50))
            .collect();
        let small_work = (100, 50, 900, 650);
        let placed = compute_tidy_layout(&items, small_work, 12, 10);

        assert_all_within_work_area(&items, &placed, small_work, 12);

        // 单张贴图本身比工作区还宽还高时，贴紧内边界左上角而不 panic
        let giant = vec![(99, 2400, 1600)];
        let giant_placed = compute_tidy_layout(&giant, small_work, 12, 10);
        assert_eq!(giant_placed, vec![(99, 112, 62)]);
    }

    #[test]
    fn snapshot_save_remove_and_restore_clears_state() {
        let _guard = SNAPSHOT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _ = take_snapshot();
        assert!(!has_snapshot());

        save_snapshot(vec![(101, 120, 80), (202, 540, 260), (303, 900, 400)]);
        assert!(has_snapshot());

        remove_from_snapshot(202);
        assert!(has_snapshot());

        let restored = take_snapshot();
        assert_eq!(restored, vec![(101, 120, 80), (303, 900, 400)]);
        assert!(!has_snapshot(), "取出快照后必须清空，避免重复还原");
        assert!(take_snapshot().is_empty());
    }
}
