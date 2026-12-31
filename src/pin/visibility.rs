// SPDX-License-Identifier: GPL-3.0-only
use super::*;

/// 一键隐藏 / 恢复显示全部存活贴图（`Ctrl+Shift+2`），返回切换后的隐藏状态（`true` = 已隐藏）。
pub fn toggle_hide_all() -> bool {
    let hwnds = pins().clone();
    if hwnds.is_empty() {
        ALL_HIDDEN.store(false, Ordering::Relaxed);
        return false;
    }
    // 若当前已有单张隐藏且全部贴图均不可见，则视为恢复显示
    let all_currently_invisible = hwnds
        .iter()
        .all(|&h| unsafe { !IsWindowVisible(HWND(h as *mut _)).as_bool() });
    let hide = if all_currently_invisible {
        false
    } else {
        !ALL_HIDDEN.load(Ordering::Relaxed)
    };
    ALL_HIDDEN.store(hide, Ordering::Relaxed);
    if !hide {
        SHAKE_HIDDEN.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
    for h in hwnds {
        let hwnd = HWND(h as *mut _);
        unsafe {
            sync_anim_for_visibility(hwnd, !hide);
            let _ = ShowWindow(hwnd, if hide { SW_HIDE } else { SW_SHOWNOACTIVATE });
            if !hide && let Some((_, topmost_hwnd)) = read_pin_group_and_topmost(hwnd) {
                let _ = SetWindowPos(
                    hwnd,
                    Some(topmost_hwnd),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
    }
    live::set_all_hidden(hide);
    hide
}

/// `B` 键：隐藏当前贴图（若因此全部贴图均隐藏，同步标记 `ALL_HIDDEN` 以便一键唤回）。
pub(crate) fn hide_pin(hwnd: HWND) {
    unsafe {
        sync_anim_for_visibility(hwnd, false);
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    let hwnds = pins().clone();
    if !hwnds.is_empty()
        && hwnds
            .iter()
            .all(|&h| unsafe { !IsWindowVisible(HWND(h as *mut _)).as_bool() })
    {
        ALL_HIDDEN.store(true, Ordering::Relaxed);
    }
}

/// `V` 键：隐藏除 `keep` 外的所有可见贴图，返回本次隐藏数量。
pub(crate) fn hide_other_pins(keep: HWND) -> usize {
    let hwnds = pins().clone();
    let mut hidden = 0usize;
    for h in hwnds {
        let target = HWND(h as *mut _);
        if target == keep {
            continue;
        }
        unsafe {
            if IsWindowVisible(target).as_bool() {
                sync_anim_for_visibility(target, false);
                let _ = ShowWindow(target, SW_HIDE);
                hidden += 1;
            }
        }
    }
    hidden
}

/// 是否存在任意已隐藏的贴图（含 `B`/`V` 单张隐藏与全局隐藏）。
pub(crate) fn any_hidden() -> bool {
    ALL_HIDDEN.load(Ordering::Relaxed)
        || pins()
            .iter()
            .any(|&h| unsafe { !IsWindowVisible(HWND(h as *mut _)).as_bool() })
}

/// 经由原始 `*const PinWindow` 指针只读提取 `(group, topmost_hwnd)`，不构造 `&mut PinWindow`，
/// 避免在 `PinWindow` 自身消息回调（例如右键分组子菜单）内触发可变引用别名 UB。
pub(super) unsafe fn read_pin_group_and_topmost(hwnd: HWND) -> Option<(String, HWND)> {
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return None;
        }
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const window::PinWindow;
        if ptr.is_null() {
            return None;
        }
        let group = (&*std::ptr::addr_of!((*ptr).group)).clone();
        let topmost = *std::ptr::addr_of!((*ptr).topmost);
        let z = if topmost { HWND_TOPMOST } else { HWND_NOTOPMOST };
        Some((group, z))
    }
}

/// 通过只读裸指针同步动图定时器开关，不构造 `&mut PinWindow`（即使在贴图自身消息回调中调用也无别名 UB）。
unsafe fn sync_anim_for_visibility(hwnd: HWND, visible: bool) {
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return;
        }
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const window::PinWindow;
        if ptr.is_null() {
            return;
        }
        (*ptr).sync_anim_visibility(visible);
    }
}

/// 恢复显示全部被隐藏的贴图（右键菜单、分组菜单与 `B`/`V` 后快速恢复用）。
pub fn show_all_pins() {
    ALL_HIDDEN.store(false, Ordering::Relaxed);
    SHAKE_HIDDEN.lock().unwrap_or_else(|e| e.into_inner()).clear();
    for h in pins().clone() {
        let hwnd = HWND(h as *mut _);
        unsafe {
            sync_anim_for_visibility(hwnd, true);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            if let Some((_, topmost_hwnd)) = read_pin_group_and_topmost(hwnd) {
                let _ = SetWindowPos(
                    hwnd,
                    Some(topmost_hwnd),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
    }
    live::set_all_hidden(false);
}

/// 统计当前全部存活贴图的分组摘要（`DEFAULT_GROUP` 置顶，其余按名称升序）。
pub fn group_summaries() -> Vec<group::GroupSummary> {
    let hwnds = pins().clone();
    let mut entries: Vec<(String, bool)> = Vec::with_capacity(hwnds.len());
    for h in hwnds {
        let hwnd = HWND(h as *mut _);
        unsafe {
            if let Some((group_name, _)) = read_pin_group_and_topmost(hwnd) {
                let vis = IsWindowVisible(hwnd).as_bool();
                entries.push((group_name, vis));
            }
        }
    }
    group::summarize_groups(entries.iter().map(|(name, vis)| (name.as_str(), *vis)))
}

/// 当前是否存在自定义分组（存在非默认分组名或分组数 >= 2 时返回 `true`）。
pub fn has_custom_groups() -> bool {
    let summaries = group_summaries();
    summaries.len() >= 2 || summaries.iter().any(|g| g.name != group::DEFAULT_GROUP)
}

/// 仅显示指定分组的贴图，隐藏其余分组的贴图；返回可见目标组贴图数量。
pub fn show_group_only(target_group: &str) -> usize {
    let target = group::normalize_group_name(target_group);
    let hwnds = pins().clone();
    SHAKE_HIDDEN.lock().unwrap_or_else(|e| e.into_inner()).clear();
    let mut shown = 0usize;
    for h in hwnds {
        let hwnd = HWND(h as *mut _);
        unsafe {
            if let Some((group_name, topmost_hwnd)) = read_pin_group_and_topmost(hwnd) {
                if group_name == target {
                    sync_anim_for_visibility(hwnd, true);
                    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                    let _ = SetWindowPos(
                        hwnd,
                        Some(topmost_hwnd),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                    shown += 1;
                } else {
                    sync_anim_for_visibility(hwnd, false);
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
            }
        }
    }
    ALL_HIDDEN.store(shown == 0 && !pins().is_empty(), Ordering::Relaxed);
    shown
}

/// 批量显示或隐藏指定分组的贴图，并同步全局 `ALL_HIDDEN` 状态。
pub fn set_group_visible(target_group: &str, visible: bool) -> usize {
    let target = group::normalize_group_name(target_group);
    let hwnds = pins().clone();
    if visible {
        SHAKE_HIDDEN.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
    let mut changed = 0usize;
    for h in &hwnds {
        let hwnd = HWND(*h as *mut _);
        unsafe {
            if let Some((group_name, topmost_hwnd)) = read_pin_group_and_topmost(hwnd)
                && group_name == target
            {
                sync_anim_for_visibility(hwnd, visible);
                let _ = ShowWindow(hwnd, if visible { SW_SHOWNOACTIVATE } else { SW_HIDE });
                if visible {
                    let _ = SetWindowPos(
                        hwnd,
                        Some(topmost_hwnd),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
                changed += 1;
            }
        }
    }
    let all_invisible = !hwnds.is_empty()
        && hwnds
            .iter()
            .all(|&h| unsafe { !IsWindowVisible(HWND(h as *mut _)).as_bool() });
    ALL_HIDDEN.store(all_invisible, Ordering::Relaxed);
    changed
}

/// 切换指定分组可见性：组内有可见贴图时隐藏全组，全隐藏时恢复显示全组；返回切换后是否可见。
pub fn toggle_group_visibility(target_group: &str) -> bool {
    let target = group::normalize_group_name(target_group);
    let any_vis = group_summaries()
        .into_iter()
        .find(|g| g.name == target)
        .is_some_and(|g| g.has_visible());
    let next_vis = !any_vis;
    set_group_visible(&target, next_vis);
    next_vis
}

/// 关闭指定分组内的全部贴图；返回投递 `WM_CLOSE` 的数量。
pub fn close_group(target_group: &str) -> usize {
    let target = group::normalize_group_name(target_group);
    let hwnds = pins().clone();
    let mut closed = 0usize;
    for h in hwnds {
        let hwnd = HWND(h as *mut _);
        unsafe {
            if let Some((group_name, _)) = read_pin_group_and_topmost(hwnd)
                && group_name == target
            {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                closed += 1;
            }
        }
    }
    closed
}

/// `Tab` / `Shift+Tab`：在当前可见的贴图之间循环切换焦点。
pub(crate) fn cycle_focus(current: HWND, backward: bool) {
    let visible: Vec<HWND> = pins()
        .iter()
        .map(|&h| HWND(h as *mut _))
        .filter(|&h| unsafe { IsWindowVisible(h).as_bool() })
        .collect();
    if visible.len() < 2 {
        return;
    }
    let idx = visible.iter().position(|&h| h == current).unwrap_or(0);
    let next_idx = if backward {
        (idx + visible.len() - 1) % visible.len()
    } else {
        (idx + 1) % visible.len()
    };
    let next = visible[next_idx];
    window::focus_pin(next);
}
