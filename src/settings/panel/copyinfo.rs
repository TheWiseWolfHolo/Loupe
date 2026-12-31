// SPDX-License-Identifier: GPL-3.0-only
//! 关于页「复制诊断信息」轻通知：纯本地写入剪贴板，按成功/失败用独立语义状态色提示，
//! 点击任意处即可收起，不跳转外部网页。一次性 `SetTimer`，待机 CPU 保持 0%。

use std::time::Duration;

use tiny_skia::{PathBuilder, Pixmap, Transform};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use crate::overlay::geometry::{SelRect, in_rect};
use crate::overlay::shape::{paint_of, rounded_rect};
use crate::render::text::{self as dwrite, FontSpec};

use super::Panel;
use super::draw::draw_spec_vcenter;

/// 通知停留时长。
pub(super) const HOLD: Duration = Duration::from_secs(3);
/// 面板定时器 ID。
pub(super) const TIMER_ID: usize = 1;

const TOAST_OK: &str = "已复制系统诊断信息到剪贴板";
const TOAST_FAIL: &str = "未能写入剪贴板，请重试";

impl Panel {
    /// 复制系统诊断信息到剪贴板并弹底部轻提示。
    pub(super) fn start_feedback(&mut self) {
        match crate::diagnose::copy_report(&self.config) {
            Ok(()) => {
                self.toast = Some(TOAST_OK.to_string());
                self.toast_ok = true;
            }
            Err(_) => {
                self.toast = Some(TOAST_FAIL.to_string());
                self.toast_ok = false;
            }
        }
        unsafe {
            SetTimer(Some(self.hwnd), TIMER_ID, HOLD.as_millis() as u32, None);
        }
    }
}

/// 定时器到点：收起通知并重绘。
pub(super) fn on_timer(hwnd: HWND) {
    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER_ID);
    }
    if let Some(panel) = super::window::app_from(hwnd)
        && panel.toast.take().is_some()
    {
        super::window::repaint_full(hwnd, panel);
    }
}

/// 通知胶囊矩形（绘制与命中共用）。
pub(super) fn toast_rect(panel: &Panel, height: i32) -> Option<SelRect> {
    let text = panel.toast.as_deref()?;
    let s = panel.scale;
    let spec = FontSpec::ui(13.5 * s);
    let (tw, _) = dwrite::measure(text, &spec);
    let pad_x = 14.0 * s;
    let dot_space = 14.0 * s;
    let w = pad_x * 2.0 + dot_space + tw;
    let h = 36.0 * s;
    let x = (panel.content_w() as f32 - w) / 2.0;
    let y = height as f32 - h - 14.0 * s;
    Some(SelRect {
        x: x as i32,
        y: y as i32,
        w: w as i32,
        h: h as i32,
    })
}

/// 通知是否在鼠标下。
pub(super) fn is_over(panel: &Panel, x: i32, y: i32) -> bool {
    let height = panel.layout().height;
    toast_rect(panel, height).is_some_and(|toast| in_rect(toast, x, y))
}

/// 点击通知即收起并吞掉事件。
pub(super) fn on_click(panel: &mut Panel, x: i32, y: i32) -> bool {
    let height = panel.layout().height;
    let Some(toast) = toast_rect(panel, height) else {
        return false;
    };
    if !in_rect(toast, x, y) {
        return false;
    }
    panel.toast = None;
    true
}

/// 通知条绘制：语义状态软底 + 1px 语义边 + 6px 状态圆点 + 居中文字。
pub(super) fn draw_toast(pixmap: &mut Pixmap, panel: &Panel, height: i32) {
    let Some(toast) = toast_rect(panel, height) else {
        return;
    };
    let p = panel.palette;
    let s = panel.scale;
    let (fill, border, dot, fg) = if panel.toast_ok {
        (p.success_soft, p.success_border, p.success, p.text)
    } else {
        (p.error_soft, p.error_border, p.error, p.error)
    };
    rounded_rect(pixmap, toast, 10.0 * s, fill, Some(border));

    let dot_r = 3.0 * s;
    let cx = toast.x as f32 + 14.0 * s + dot_r;
    let cy = toast.y as f32 + toast.h as f32 / 2.0;
    let mut pb = PathBuilder::new();
    pb.push_circle(cx, cy, dot_r);
    if let Some(path) = pb.finish() {
        pixmap.fill_path(
            &path,
            &paint_of(dot),
            tiny_skia::FillRule::Winding,
            Transform::identity(),
            None,
        );
    }

    let text = panel.toast.as_deref().unwrap_or_default();
    let spec = FontSpec::ui(13.5 * s);
    let tx = cx + dot_r + 8.0 * s;
    draw_spec_vcenter(pixmap, tx, toast.y, toast.h, text, &spec, fg);
}
