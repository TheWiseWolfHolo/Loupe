// SPDX-License-Identifier: GPL-3.0-only
//! UIA 的矩形工具（二级）：全部是屏幕物理像素 `(x, y, w, h)` 的纯计算，
//! 不碰 COM，便于单测。含「自绘程序兜底用的客户区」与「子窗口快速枚举」。

use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::core::BOOL;

/// 屏幕物理像素矩形：(x, y, w, h)。
pub(in crate::overlay) type Rect4 = (i32, i32, i32, i32);

/// 与整窗尺寸差距在此像素以内视为「等同整窗」，不作为子控件输出。
pub(super) const FRAME_EPS: i32 = 4;
/// 子控件候选最小边长（过滤 1~3px 的细线或不可见占位）。
pub(super) const MIN_RECT_SIDE: i32 = 4;
/// Win32 子窗口枚举上限，防止老式多文档窗口无界膨胀。
const MAX_CHILD_WINDOWS: usize = 256;

/// 点是否落在矩形内（半开区间）。
pub(super) fn contains((x, y, w, h): Rect4, (px, py): (i32, i32)) -> bool {
    px >= x && px < x.saturating_add(w) && py >= y && py < y.saturating_add(h)
}

/// 矩形裁剪（半开区间），不相交返回 `None`。
pub(super) fn clip(r: Rect4, frame: Rect4) -> Option<Rect4> {
    let x0 = r.0.max(frame.0);
    let y0 = r.1.max(frame.1);
    let x1 = r.0.saturating_add(r.2).min(frame.0.saturating_add(frame.2));
    let y1 = r.1.saturating_add(r.3).min(frame.1.saturating_add(frame.3));
    (x1 > x0 && y1 > y0).then_some((x0, y0, x1 - x0, y1 - y0))
}

/// 裁剪后的矩形是否几乎等同于整窗（宽高差都不超过 `FRAME_EPS`）。
pub(super) fn is_near_frame(clipped: Rect4, frame: Rect4) -> bool {
    (frame.2 - clipped.2).abs() <= FRAME_EPS && (frame.3 - clipped.3).abs() <= FRAME_EPS
}

/// 已裁剪矩形是否可作为子控件候选（边长 >= `MIN_RECT_SIDE` 且不接近整窗）。
pub(super) fn is_emittable(clipped: Rect4, frame: Rect4) -> bool {
    clipped.2 >= MIN_RECT_SIDE && clipped.3 >= MIN_RECT_SIDE && !is_near_frame(clipped, frame)
}

/// 裁到窗口边框并过滤整窗尺寸与 `< 4x4` 微小噪点；可用于子控件候选时返回 `Some`。
pub(super) fn useful_subrect(r: Rect4, frame: Rect4) -> Option<Rect4> {
    let c = clip(r, frame)?;
    is_emittable(c, frame).then_some(c)
}

/// 客户区作为兜底层级：UIA 什么都没给或仅露出标题栏按钮时用。
/// 与整窗几乎相同（无边框窗口）就返回 `None`，这一档没有信息量。
pub(super) fn useful_client_level(client: Rect4, frame: Rect4) -> Option<Rect4> {
    useful_subrect(client, frame)
}

/// 取窗口客户区（屏幕物理像素）。
pub(super) fn client_area(hwnd: isize, frame: Rect4) -> Option<Rect4> {
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
    let h = HWND(hwnd as *mut core::ffi::c_void);
    let mut rc = RECT::default();
    unsafe { GetClientRect(h, &mut rc) }.ok()?;
    let (w, height) = (rc.right.saturating_sub(rc.left), rc.bottom.saturating_sub(rc.top));
    if w <= 0 || height <= 0 {
        return None;
    }
    let mut origin = POINT { x: 0, y: 0 };
    if !unsafe { ClientToScreen(h, &mut origin) }.as_bool() {
        return None;
    }
    useful_client_level((origin.x, origin.y, w, height), frame)
}

struct EnumChildrenCtx {
    frame: Rect4,
    out: Vec<Rect4>,
}

/// 快照初始种子：可见子 HWND 矩形加上窗口客户区兜底（总耗时 <0.2ms）。
pub(super) fn seed_window_rects(hwnd: isize, frame: Rect4) -> Vec<Rect4> {
    let mut rects = child_window_rects(hwnd, frame);
    if let Some(ca) = client_area(hwnd, frame) {
        rects.push(ca);
    }
    rects
}

/// 快速枚举可见子 HWND 的屏幕矩形（通常 <0.2ms），为传统 Win32 / Qt / 资源管理器面板兜底。
pub(super) fn child_window_rects(hwnd: isize, frame: Rect4) -> Vec<Rect4> {
    use windows::Win32::UI::WindowsAndMessaging::EnumChildWindows;
    let mut ctx = EnumChildrenCtx { frame, out: Vec::new() };
    let parent = HWND(hwnd as *mut core::ffi::c_void);
    unsafe {
        let _ = EnumChildWindows(Some(parent), Some(enum_child_cb), LPARAM((&raw mut ctx) as isize));
    }
    ctx.out
}

unsafe extern "system" fn enum_child_cb(child: HWND, lparam: LPARAM) -> BOOL {
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsWindowVisible};
    let ctx = unsafe { &mut *(lparam.0 as *mut EnumChildrenCtx) };
    if ctx.out.len() >= MAX_CHILD_WINDOWS {
        return BOOL(0);
    }
    if unsafe { IsWindowVisible(child).as_bool() } {
        let mut rc = RECT::default();
        if unsafe { GetWindowRect(child, &mut rc) }.is_ok() {
            let raw = (
                rc.left,
                rc.top,
                rc.right.saturating_sub(rc.left),
                rc.bottom.saturating_sub(rc.top),
            );
            if let Some(c) = useful_subrect(raw, ctx.frame) {
                ctx.out.push(c);
            }
        }
    }
    BOOL(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 裁剪：与窗口求交，完全不相交返回 None。
    #[test]
    fn clip_intersects_frame() {
        let frame = (100, 100, 800, 600);
        assert_eq!(clip((150, 200, 100, 50), frame), Some((150, 200, 100, 50)));
        assert_eq!(clip((50, 50, 200, 200), frame), Some((100, 100, 150, 150)));
        assert_eq!(clip((2000, 2000, 10, 10), frame), None);
    }

    /// 客户区兜底：比整窗小就用，与整窗几乎相同就丢掉（无边框窗口）。
    #[test]
    fn client_level_only_when_smaller() {
        let frame = (100, 100, 800, 600);
        assert_eq!(
            useful_client_level((108, 131, 784, 561), frame),
            Some((108, 131, 784, 561))
        );
        assert_eq!(useful_client_level((100, 100, 800, 600), frame), None);
        assert_eq!(useful_client_level((100, 100, 798, 598), frame), None);
    }

    /// 点包含判定：半开区间，与屏幕像素的习惯一致（右下边界不属于该元素）。
    #[test]
    fn contains_is_half_open() {
        let r = (10, 10, 20, 20);
        assert!(contains(r, (10, 10)));
        assert!(contains(r, (29, 29)));
        assert!(!contains(r, (30, 20)));
        assert!(!contains(r, (20, 30)));
        assert!(!contains(r, (9, 10)));
    }

    /// 子矩形筛选：过滤与整窗差距 <= 4px 的包装容器和 < 4x4 的噪点。
    #[test]
    fn useful_subrect_filters_frame_and_tiny_noise() {
        let frame = (0, 0, 1000, 800);
        assert!(is_near_frame((0, 0, 996, 796), frame), "差 4px 仍视作整窗");
        assert!(!is_near_frame((0, 0, 995, 800), frame), "宽差 5px 应保留");
        assert_eq!(useful_subrect((0, 0, 1000, 800), frame), None);
        assert_eq!(useful_subrect((2, 2, 996, 796), frame), None);
        assert_eq!(useful_subrect((10, 10, 3, 20), frame), None);
        assert_eq!(useful_subrect((10, 10, 20, 3), frame), None);
        assert_eq!(useful_subrect((10, 10, 4, 4), frame), Some((10, 10, 4, 4)));
        assert_eq!(useful_subrect((-20, 10, 120, 50), frame), Some((0, 10, 100, 50)));
    }
}
