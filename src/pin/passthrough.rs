// SPDX-License-Identifier: GPL-3.0-only
//! 贴图鼠标穿透（`WS_EX_TRANSPARENT`）：开启后鼠标点击/滚轮直接穿透贴图落到底层窗口，
//! 可在贴图右键菜单或聚焦贴图内按 `Ctrl+T` 启用，在托盘右键菜单「取消全部贴图穿透」一键恢复。

use std::sync::Mutex;

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetWindowLongW, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SetWindowLongW, SetWindowPos, WS_EX_TRANSPARENT,
};

/// 当前处于鼠标穿透状态的贴图句柄列表（HWND 非 Send，存原生指针值）。
static PASSTHROUGH: Mutex<Vec<usize>> = Mutex::new(Vec::new());

fn lock() -> std::sync::MutexGuard<'static, Vec<usize>> {
    PASSTHROUGH.lock().unwrap_or_else(|e| e.into_inner())
}

/// 设置单个贴图的鼠标穿透开关。
pub(super) fn set(hwnd: HWND, on: bool) {
    let key = hwnd.0 as usize;
    unsafe {
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE);
        let flag = WS_EX_TRANSPARENT.0 as i32;
        let next = if on { ex | flag } else { ex & !flag };
        if next != ex {
            SetWindowLongW(hwnd, GWL_EXSTYLE, next);
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }
    let mut list = lock();
    if on {
        if !list.contains(&key) {
            list.push(key);
        }
    } else {
        list.retain(|&h| h != key);
    }
}

/// 切换单个贴图的鼠标穿透状态，返回切换后的状态。
pub(super) fn toggle(hwnd: HWND) -> bool {
    let on = !lock().contains(&(hwnd.0 as usize));
    set(hwnd, on);
    on
}

/// 是否存在处于穿透状态的贴图（供托盘菜单决定是否显示「取消全部贴图穿透」）。
pub fn any() -> bool {
    !lock().is_empty()
}

/// 取消全部贴图的鼠标穿透状态。
pub fn clear_all() {
    let hwnds = lock().clone();
    for h in hwnds {
        set(HWND(h as *mut _), false);
    }
}

/// 贴图窗口销毁时同步清理登记。
pub(super) fn unregister(hwnd: HWND) {
    lock().retain(|&h| h != hwnd.0 as usize);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracking_unregister_clears_state() {
        let fake = HWND(0xDEAD_BEEFusize as *mut _);
        {
            let mut l = lock();
            if !l.contains(&(fake.0 as usize)) {
                l.push(fake.0 as usize);
            }
        }
        assert!(any());
        unregister(fake);
        assert!(!lock().contains(&(fake.0 as usize)));
    }
}
