// SPDX-License-Identifier: GPL-3.0-only
use super::*;

/// 将全部可见贴图按 12px 间距水平并排对齐（便于多图并排对比，超宽自动折行）。
pub fn align_all_horizontal() {
    align_visible_pins(true);
}

/// 将全部可见贴图左缘对齐并按 12px 间距垂直堆叠（超高自动换列）。
pub fn align_all_left() {
    align_visible_pins(false);
}

/// 将所有可见且未锁定的贴图在目标显示器工作区内无重叠散开整理，并记录整理前位置供一键撤销。
pub(crate) fn tidy_all_pins(anchor_hwnd: HWND) -> usize {
    let all_hwnds: Vec<HWND> = pins().iter().map(|&h| HWND(h as *mut _)).collect();
    let mut entries: Vec<(HWND, i32, i32, i32, i32)> = Vec::new();
    for h in all_hwnds {
        let visible = unsafe { IsWindowVisible(h).as_bool() };
        if !visible {
            continue;
        }
        let locked = unsafe { dib::pin_from(h) }.is_some_and(|w| w.locked);
        if locked {
            continue;
        }
        let mut r = RECT::default();
        if unsafe { GetWindowRect(h, &mut r) }.is_ok() {
            entries.push((h, r.left, r.top, (r.right - r.left).max(1), (r.bottom - r.top).max(1)));
        }
    }
    if entries.len() < 2 {
        return 0;
    }

    let mut anchor_rect = RECT::default();
    let (ax, ay) = if unsafe { GetWindowRect(anchor_hwnd, &mut anchor_rect) }.is_ok() {
        (
            (anchor_rect.left + anchor_rect.right) / 2,
            (anchor_rect.top + anchor_rect.bottom) / 2,
        )
    } else {
        (entries[0].1, entries[0].2)
    };
    let (wx, wy, ww, wh) = monitor_work_area_at(ax, ay);
    let work_rc = (wx, wy, wx.saturating_add(ww), wy.saturating_add(wh));

    let snapshot: Vec<(isize, i32, i32)> = entries.iter().map(|&(h, x, y, _, _)| (h.0 as isize, x, y)).collect();
    tidy::save_snapshot(snapshot);

    let items: Vec<(usize, i32, i32)> = entries
        .iter()
        .enumerate()
        .map(|(idx, &(_, _, _, w, h))| (idx, w, h))
        .collect();
    let placed = tidy::compute_tidy_layout(&items, work_rc, TIDY_MARGIN_PX, TIDY_GAP_PX);

    let mut moved = 0usize;
    for (idx, nx, ny) in placed {
        if let Some(&(hwnd, _, _, _, _)) = entries.get(idx)
            && unsafe { SetWindowPos(hwnd, None, nx, ny, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) }.is_ok()
        {
            moved += 1;
        }
    }

    if moved > 0
        && let Some(win) = unsafe { dib::pin_from(anchor_hwnd) }
    {
        win.show_toast(format!("已整理 {moved} 张贴图"));
    }
    moved
}

/// 将还原坐标 `(old_x, old_y)` 钳制到最近有效显示器工作区 `work_area = (wx, wy, ww, wh)` 内，
/// 避免整理后拔掉外接副屏再撤销把贴图移出可视区域。
pub(super) fn clamp_window_origin_to_work_area(
    old_x: i32,
    old_y: i32,
    win_w: i32,
    win_h: i32,
    work_area: (i32, i32, i32, i32),
) -> (i32, i32) {
    let (wx, wy, ww, wh) = work_area;
    let w = win_w.max(1);
    let h = win_h.max(1);
    let max_x = wx.saturating_add(ww.max(1)).saturating_sub(w).max(wx);
    let max_y = wy.saturating_add(wh.max(1)).saturating_sub(h).max(wy);
    (old_x.clamp(wx, max_x), old_y.clamp(wy, max_y))
}

pub(super) fn apply_tidy_restore<S, W, M>(
    saved: &[(isize, i32, i32)],
    mut window_size: S,
    mut work_area_for: W,
    mut move_window: M,
) -> usize
where
    S: FnMut(isize) -> Option<(i32, i32)>,
    W: FnMut(i32, i32) -> (i32, i32, i32, i32),
    M: FnMut(isize, i32, i32) -> bool,
{
    let mut restored = 0usize;
    for &(hwnd_raw, old_x, old_y) in saved {
        let Some((win_w, win_h)) = window_size(hwnd_raw) else {
            continue;
        };
        let work = work_area_for(old_x, old_y);
        let (nx, ny) = clamp_window_origin_to_work_area(old_x, old_y, win_w, win_h, work);
        if move_window(hwnd_raw, nx, ny) {
            restored += 1;
        }
    }
    restored
}

/// 还原上一次散开整理前的各贴图位置（仅作用于仍存活且未锁定的贴图，钳制到当前有效显示器工作区，
/// 返回实际移动成功的窗口数量并清空快照）。
pub(crate) fn restore_tidy_layout() -> usize {
    let saved = tidy::take_snapshot();
    if saved.is_empty() {
        return 0;
    }
    let alive = pins().clone();
    apply_tidy_restore(
        &saved,
        |hwnd_raw| {
            let h_usize = hwnd_raw as usize;
            if !alive.contains(&h_usize) {
                return None;
            }
            let hwnd = HWND(hwnd_raw as *mut _);
            if !unsafe { IsWindow(Some(hwnd)).as_bool() } {
                return None;
            }
            if unsafe { dib::pin_from(hwnd) }.is_some_and(|w| w.locked) {
                return None;
            }
            let mut r = RECT::default();
            if unsafe { GetWindowRect(hwnd, &mut r) }.is_ok() {
                Some(((r.right - r.left).max(1), (r.bottom - r.top).max(1)))
            } else {
                Some((1, 1))
            }
        },
        monitor_work_area_at,
        |hwnd_raw, nx, ny| {
            let hwnd = HWND(hwnd_raw as *mut _);
            unsafe { SetWindowPos(hwnd, None, nx, ny, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) }.is_ok()
        },
    )
}

/// 当前是否存在可一键撤销的整理前位置快照。
pub(crate) fn has_saved_tidy_layout() -> bool {
    tidy::has_snapshot()
}

pub(super) fn align_visible_pins(horizontal: bool) {
    let mut entries: Vec<(HWND, (i32, i32, i32, i32))> = pins()
        .iter()
        .map(|&h| HWND(h as *mut _))
        .filter(|&h| unsafe { IsWindowVisible(h).as_bool() && !is_pin_locked_readonly(h) })
        .map(|h| {
            let mut r = RECT::default();
            unsafe {
                let _ = GetWindowRect(h, &mut r);
            }
            (h, (r.left, r.top, (r.right - r.left).max(1), (r.bottom - r.top).max(1)))
        })
        .collect();
    if entries.len() < 2 {
        return;
    }
    if horizontal {
        entries.sort_by_key(|&(_, (l, t, _, _))| (l, t));
    } else {
        entries.sort_by_key(|&(_, (l, t, _, _))| (t, l));
    }
    let anchor = entries[0].1;
    let work_area = monitor_work_area_at(anchor.0, anchor.1);
    let rects: Vec<(i32, i32, i32, i32)> = entries.iter().map(|&(_, r)| r).collect();
    let targets = if horizontal {
        tools::compute_horizontal_alignment(&rects, work_area, ALIGN_GAP_PX)
    } else {
        tools::compute_vertical_alignment(&rects, work_area, ALIGN_GAP_PX)
    };
    for ((hwnd, _), (nx, ny)) in entries.into_iter().zip(targets) {
        unsafe {
            let z = dib::pin_from(hwnd).map(|w| w.topmost_hwnd());
            let _ = SetWindowPos(hwnd, z, nx, ny, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }
}

/// 通过只读裸指针判断贴图是否已锁定，避免在贴图自身消息回调里触发 `&mut PinWindow` 别名。
unsafe fn is_pin_locked_readonly(hwnd: HWND) -> bool {
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return false;
        }
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const window::PinWindow;
        !ptr.is_null() && *std::ptr::addr_of!((*ptr).locked)
    }
}

pub(super) fn monitor_work_area_at(x: i32, y: i32) -> (i32, i32, i32, i32) {
    unsafe {
        let mon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        if !mon.0.is_null() {
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(mon, &mut info).as_bool() {
                let r = info.rcWork;
                return (r.left, r.top, (r.right - r.left).max(1), (r.bottom - r.top).max(1));
            }
        }
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
            GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
        )
    }
}
