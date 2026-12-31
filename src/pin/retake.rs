// SPDX-License-Identifier: GPL-3.0-only
//! 原位复拍只用于人工对比。来源不持久化，编辑替换、旋转、裁剪后失效。
use super::window::PinWindow;
use tiny_skia::{IntSize, Pixmap};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Source {
    window: isize,
    process: u32,
    bounds: RECT,
    area: (i32, i32, u32, u32),
}

impl Source {
    pub(crate) fn new(window: isize, area: (i32, i32, u32, u32)) -> Option<Self> {
        if window == 0 {
            return None;
        }
        let hwnd = HWND(window as *mut _);
        let mut bounds = RECT::default();
        let mut process = 0;
        unsafe {
            GetWindowRect(hwnd, &mut bounds).ok()?;
            GetWindowThreadProcessId(hwnd, Some(&mut process));
        }
        if process == 0 || process == std::process::id() {
            return None;
        }
        let (x, y, w, h) = area;
        if x < bounds.left
            || y < bounds.top
            || x.saturating_add_unsigned(w) > bounds.right
            || y.saturating_add_unsigned(h) > bounds.bottom
        {
            return None;
        }
        Some(Self {
            window,
            process,
            bounds,
            area,
        })
    }

    fn same_window(&self) -> bool {
        let (x, y, w, h) = self.area;
        let pt = POINT {
            x: x + (w / 2) as i32,
            y: y + (h / 2) as i32,
        };
        let now = unsafe { GetAncestor(WindowFromPoint(pt), GA_ROOT) };
        now.0 as isize == self.window
            && Self::new(self.window, self.area).is_some_and(|s| s.process == self.process && s.bounds == self.bounds)
    }
}

pub(crate) fn bind_source(hwnd: HWND, source: Option<Source>) {
    if let Some(win) = unsafe { super::dib::pin_from(hwnd) } {
        win.source = source;
    }
}

impl PinWindow {
    pub(super) fn retake(&mut self) -> Result<(), String> {
        let source = self.source.ok_or("仅支持本次直接截取的完整矩形贴图")?;
        let (x, y, w, h) = source.area;
        let before = self.export_content().ok_or("无法读取原图")?;
        let hwnd = self.hwnd();
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
            let _ = DwmFlush();
        }
        let shot = if source.same_window() {
            crate::capture::capture_desktop_region(x, y, w, h)
        } else {
            Err("来源窗口已移动或被遮挡，已保留原图".to_string())
        };
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        let after = Pixmap::from_vec(shot?.rgba, IntSize::from_wh(w, h).ok_or("复拍尺寸非法")?).ok_or("复拍失败")?;
        super::compare::open_compare(before, after, self.hinstance, self.private).map(|_| ())
    }
}
