// SPDX-License-Identifier: GPL-3.0-only
//! 步骤记录期间的鼠标钩子。低级钩子只做零阻塞事件记录并投递给工作线程，抓屏与窗口查询全部在工作线程完成。

use std::cell::RefCell;
use std::time::{SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GA_ROOT, GetAncestor, GetForegroundWindow, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, HC_ACTION, HHOOK, IsHungAppWindow, IsWindow, IsWindowVisible, MSLLHOOKSTRUCT,
    SetWindowsHookExW, UnhookWindowsHookEx, WH_MOUSE_LL, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_RBUTTONDOWN,
    WM_XBUTTONDOWN, WindowFromPoint, XBUTTON1, XBUTTON2,
};

use crate::overlay::geometry::SelRect;

use super::MouseButton;
use super::worker::CaptureFeed;

pub(super) struct WindowSnapshot {
    pub(super) pid: u32,
    pub(super) title: String,
    pub(super) rect: Option<SelRect>,
}

/// 低级鼠标钩子线程投递给工作线程的轻量点击记录（不含跨进程查询和像素抓取）。
pub(super) struct PendingStep {
    pub(super) button: MouseButton,
    pub(super) timestamp_ms: u64,
    pub(super) point: [i32; 2],
    pub(super) monitor: SelRect,
    pub(super) root_hwnd: usize,
    pub(super) pid: u32,
    /// 点击瞬间经内核无阻塞读取的窗口外框，避免窗口关闭后扩大回退到整屏暴露无关应用。
    pub(super) click_rect: Option<SelRect>,
}

pub(super) struct RawStep {
    pub(super) button: MouseButton,
    pub(super) timestamp_ms: u64,
    pub(super) point: [i32; 2],
    /// 实际抓取的屏幕区域（已预先裁到目标窗口与显示器交集，不含窗口外无关桌面像素）。
    pub(super) capture_rect: SelRect,
    pub(super) window: Option<WindowSnapshot>,
    /// 直通 RGBA 像素数据（`capture_desktop_region` 输出，已处理 HDR 色调映射与分层窗口）。
    pub(super) rgba: Vec<u8>,
}

thread_local! {
    static FEED: RefCell<Option<CaptureFeed>> = const { RefCell::new(None) };
}

pub(super) struct MouseHook(HHOOK);

impl MouseHook {
    pub(super) fn start(feed: CaptureFeed) -> Result<Self, String> {
        if FEED.with(|slot| slot.borrow().is_some()) {
            return Err("步骤记录已经在运行".into());
        }
        let module = unsafe { GetModuleHandleW(None) }.map_err(|e| format!("读取程序模块失败：{e}"))?;
        let hook = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(on_mouse), Some(module.into()), 0) }
            .map_err(|e| format!("无法安装步骤记录鼠标钩子：{e}"))?;
        FEED.with(|slot| *slot.borrow_mut() = Some(feed));
        Ok(Self(hook))
    }
}

impl Drop for MouseHook {
    fn drop(&mut self) {
        FEED.with(|slot| *slot.borrow_mut() = None);
        if let Err(e) = unsafe { UnhookWindowsHookEx(self.0) } {
            eprintln!("[loupe] 无法卸载步骤记录鼠标钩子：{e}");
        }
    }
}

unsafe extern "system" fn on_mouse(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32
        && matches!(
            wparam.0 as u32,
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
        )
    {
        // HC_ACTION 的 lParam 由系统提供，指向本次鼠标事件。
        let mouse = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        if let Some(button) = click_button(wparam.0 as u32, mouse.mouseData)
            && let Some(feed) = FEED.with(|slot| slot.borrow().clone())
        {
            let window = unsafe { WindowFromPoint(mouse.pt) };
            let root = root_window(window);
            let pid = window_pid(root);
            if window_pid(window) != std::process::id() && pid != std::process::id() {
                let click_rect = fast_window_rect(root);
                match monitor_at(mouse.pt) {
                    Ok(monitor) => {
                        let _ = feed.submit(PendingStep {
                            button,
                            timestamp_ms: timestamp_ms(),
                            point: [mouse.pt.x, mouse.pt.y],
                            monitor,
                            root_hwnd: root.0 as usize,
                            pid,
                            click_rect,
                        });
                    }
                    Err(_) => feed.note_drop(),
                }
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

pub(super) fn capture_manual() -> Result<PendingStep, String> {
    let root = root_window(unsafe { GetForegroundWindow() });
    let pid = window_pid(root);
    if root.is_invalid() || pid == std::process::id() {
        return Err("请先选中要记录的窗口".into());
    }
    let rect = window_rect(root).ok_or("无法读取前台窗口位置")?;
    let point = POINT {
        x: rect.x + rect.w / 2,
        y: rect.y + rect.h / 2,
    };
    let monitor = monitor_at(point)?;
    Ok(PendingStep {
        button: MouseButton::Manual,
        timestamp_ms: timestamp_ms(),
        point: [point.x, point.y],
        monitor,
        root_hwnd: root.0 as usize,
        pid,
        click_rect: Some(rect),
    })
}

/// 在独立快速采集阶段核验目标窗口身份并只抓取目标窗口范围（支持 HDR 与分层窗口）：
/// 若点击导致原窗口已关闭或被无关进程窗口顶替，直接丢弃而绝不扩大回退到整块显示器暴露底层私密内容。
pub(super) fn materialize(pending: PendingStep) -> Result<RawStep, String> {
    let root = HWND(pending.root_hwnd as *mut _);
    let (capture_rect, window) = if !root.is_invalid() {
        let alive = unsafe { IsWindow(Some(root)).as_bool() && IsWindowVisible(root).as_bool() }
            && window_pid(root) == pending.pid;
        if !alive {
            return Err("目标窗口已关闭或不可见，已跳过以防误录底层窗口".into());
        }
        if !matches!(pending.button, MouseButton::Manual) {
            let under_now = root_window(unsafe {
                WindowFromPoint(POINT {
                    x: pending.point[0],
                    y: pending.point[1],
                })
            });
            if under_now != root && window_pid(under_now) != pending.pid {
                return Err("点击点下窗口已切换为其他进程，已跳过以防误录无关内容".into());
            }
        }
        let snap = snapshot(root, pending.pid);
        let Some(win_rect) = snap.rect.or(pending.click_rect) else {
            return Err("无法确认目标窗口范围，禁止扩大到整屏".into());
        };
        let Some(clipped) = clip_window_to_monitor(pending.monitor, win_rect, pending.point) else {
            return Err("点击位置已脱离目标窗口范围，已跳过".into());
        };
        (clipped, Some(snap))
    } else {
        (pending.monitor, None)
    };
    let screen = crate::capture::capture_desktop_region(
        capture_rect.x,
        capture_rect.y,
        capture_rect.w as u32,
        capture_rect.h as u32,
    )?;
    Ok(RawStep {
        button: pending.button,
        timestamp_ms: pending.timestamp_ms,
        point: pending.point,
        capture_rect,
        window,
        rgba: screen.rgba,
    })
}

fn fast_window_rect(hwnd: HWND) -> Option<SelRect> {
    if hwnd.is_invalid() {
        return None;
    }
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rect) }.ok()?;
    rect_from_win32(rect)
}

fn clip_window_to_monitor(monitor: SelRect, window: SelRect, point: [i32; 2]) -> Option<SelRect> {
    let x = monitor.x.max(window.x);
    let y = monitor.y.max(window.y);
    let right = (monitor.x + monitor.w).min(window.x + window.w);
    let bottom = (monitor.y + monitor.h).min(window.y + window.h);
    (x < right && y < bottom && x <= point[0] && point[0] < right && y <= point[1] && point[1] < bottom).then_some(
        SelRect {
            x,
            y,
            w: right - x,
            h: bottom - y,
        },
    )
}

fn click_button(message: u32, data: u32) -> Option<MouseButton> {
    match message {
        WM_LBUTTONDOWN => Some(MouseButton::Left),
        WM_RBUTTONDOWN => Some(MouseButton::Right),
        WM_MBUTTONDOWN => Some(MouseButton::Middle),
        WM_XBUTTONDOWN => match (data >> 16) as u16 {
            XBUTTON1 => Some(MouseButton::Back),
            XBUTTON2 => Some(MouseButton::Forward),
            _ => None,
        },
        _ => None,
    }
}

fn monitor_at(point: POINT) -> Result<SelRect, String> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let handle = unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) };
    if !unsafe { GetMonitorInfoW(handle, &mut info) }.as_bool() {
        return Err("无法读取点击位置所在的显示器".into());
    }
    rect_from_win32(info.rcMonitor).ok_or_else(|| "显示器尺寸无效".into())
}

fn timestamp_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn root_window(hwnd: HWND) -> HWND {
    if hwnd.is_invalid() {
        return hwnd;
    }
    let ancestor = unsafe { GetAncestor(hwnd, GA_ROOT) };
    if ancestor.is_invalid() { hwnd } else { ancestor }
}

fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0;
    if !hwnd.is_invalid() {
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    }
    pid
}

fn window_rect(hwnd: HWND) -> Option<SelRect> {
    crate::overlay::dwm_frame_rect(hwnd)
        .map(|(x, y, w, h)| SelRect { x, y, w, h })
        .or_else(|| {
            let mut rect = RECT::default();
            unsafe { GetWindowRect(hwnd, &mut rect) }.ok()?;
            rect_from_win32(rect)
        })
}

fn snapshot(hwnd: HWND, pid: u32) -> WindowSnapshot {
    let rect = window_rect(hwnd);
    // 无响应窗口调用 GetWindowTextW 会跨进程阻塞，跳过标题查询改由进程名兜底。
    let title = if unsafe { IsHungAppWindow(hwnd) }.as_bool() {
        String::new()
    } else {
        let len = unsafe { GetWindowTextLengthW(hwnd) }.clamp(0, 32_767) as usize;
        let mut buf = vec![0; len + 1];
        let len = unsafe { GetWindowTextW(hwnd, &mut buf) }.max(0) as usize;
        String::from_utf16_lossy(&buf[..len])
    };
    WindowSnapshot { pid, title, rect }
}

fn rect_from_win32(rect: RECT) -> Option<SelRect> {
    let w = rect.right.checked_sub(rect.left)?;
    let h = rect.bottom.checked_sub(rect.top)?;
    (w > 0 && h > 0).then_some(SelRect {
        x: rect.left,
        y: rect.top,
        w,
        h,
    })
}
