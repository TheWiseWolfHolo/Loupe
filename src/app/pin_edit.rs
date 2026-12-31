// SPDX-License-Identifier: GPL-3.0-only
//! 贴图编辑编排：贴图窗口按空格 / 右键「编辑」后，主线程起一个
//! 只包住「贴图 + 工具栏」的小窗口覆盖层进入标注态，完成后写回同一张贴图。
//! 从 `app::mod` 拆出，控制单文件规模。

use std::path::PathBuf;
use std::sync::atomic::Ordering;

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint};
use windows::Win32::UI::Input::KeyboardAndMouse::UnregisterHotKey;
use windows::Win32::UI::WindowsAndMessaging::*;

use super::{App, ID_HOTKEY_PIN, OVERLAY_RUNNING, WM_OVERLAY_DONE, message_box};

impl App {
    /// 贴图编辑：把某张贴图的显示像素作为底图，起一个
    /// 只包住「贴图 + 工具栏」的小窗口覆盖层，直接进入标注态；完成后写回同一张贴图。
    pub fn start_pin_edit(&mut self, pin: HWND) {
        if OVERLAY_RUNNING.swap(true, Ordering::AcqRel) {
            return; // 覆盖层已在运行（含另一张贴图正在编辑）
        }
        let Some((cx, cy, cw, ch, clean_base, mut initial_objects)) = crate::pin::read_for_edit_with_doc(pin) else {
            OVERLAY_RUNNING.store(false, Ordering::Release);
            return;
        };
        let initial_scroll = crate::pin::read_edit_scroll_offset(pin);
        let layout = super::actions::edit_layout(&self.config, cw, ch, Some((cx, cy)), false);
        let (win_x, win_y, win_w, win_h) = (layout.win_x, layout.win_y, layout.win_w, layout.win_h);
        let (content_off_x, content_off_y) = (layout.content_x, layout.content_y);

        // 抓屏后再隐藏贴图：底图或含贴图（或被 seed 覆盖），无时序竞态
        let cap = match crate::capture::capture_region(win_x, win_y, win_w, win_h) {
            Ok(c) => c,
            Err(e) => {
                message_box(None, &format!("抓屏失败：{e}"), MB_OK | MB_ICONERROR);
                OVERLAY_RUNNING.store(false, Ordering::Release);
                return;
            }
        };
        crate::pin::hide(pin);
        self.pin_edit_target = Some(pin);
        for obj in &mut initial_objects {
            obj.kind.translate(content_off_x as f32, content_off_y as f32);
        }

        let hinstance = self.hinstance.0 as usize;
        let main_hwnd = self.hwnd.0 as usize; // HWND 非 Send，跨线程传原生值
        // 编辑期间撤销贴图全局热键（同 start_capture）
        let _ = unsafe { UnregisterHotKey(Some(self.hwnd), ID_HOTKEY_PIN) };
        let opts = super::actions::build_overlay_opts(
            &self.config,
            None,
            Some(crate::overlay::PinEdit {
                private: crate::pin::is_private(pin),
                rect: (content_off_x, content_off_y, layout.view_w, layout.view_h),
                pixels: clean_base,
                target: pin.0 as usize,
                initial_scroll,
                standalone_outputs: false,
            }),
            false,
        );
        std::thread::spawn(move || {
            let hinstance = HINSTANCE(hinstance as *mut _);
            let main_hwnd = HWND(main_hwnd as *mut _);
            let _ = crate::overlay::run_pin_edit_with_doc(cap, opts, initial_objects, hinstance, main_hwnd);
            OVERLAY_RUNNING.store(false, Ordering::Release);
            // 请求主线程重注册贴图热键；若未走完成消息（取消/复制/保存），恢复贴图显示
            let _ = unsafe { PostMessageW(Some(main_hwnd), WM_OVERLAY_DONE, WPARAM(0), LPARAM(0)) };
        });
    }
}

impl App {
    /// 贴图右键「另存为」：弹原生保存对话框，按所选格式保存贴图内容像素。
    /// 复用截图保存的偏好：文件名模板 + 上次格式 / 目录。
    pub fn save_pin_as(&mut self, pin: HWND) {
        let Some(pm) = crate::pin::export_content(pin) else {
            return;
        };
        let ext = self.config.last_save_ext.as_deref().unwrap_or("png").to_string();
        let name = format!("{}.{ext}", crate::output::base_name(self.config.name_style));
        let dir = self
            .config
            .last_save_dir
            .as_ref()
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
            .unwrap_or_else(crate::output::default_save_dir);
        let dir = dir.is_dir().then_some(dir);
        let Some(path) = crate::app::filedlg::pick_save_file(pin, dir.as_deref(), &name, &ext) else {
            return;
        };
        // 记住本次格式与目录（同覆盖层保存）
        if let Some(e) = path.extension().and_then(|e| e.to_str()) {
            self.config.last_save_ext = Some(e.to_string());
        }
        if let Some(parent) = path.parent() {
            self.config.last_save_dir = Some(parent.to_string_lossy().into_owned());
        }
        self.config.save();
        // 文件写出（含 WebP 编码）丢到后台线程，避免阻塞主线程 UI（审查 P3）
        std::thread::spawn(move || {
            if let Err(e) = crate::output::save_file(&pm, &path) {
                message_box(None, &format!("保存失败：{e}"), MB_OK | MB_ICONERROR);
            }
        });
    }
}

/// 查询目标屏幕点所在显示器的可用工作区 `(left, top, right, bottom)`（避开任务栏）。
pub(super) fn monitor_work_area_at(x: i32, y: i32) -> (i32, i32, i32, i32) {
    unsafe {
        let mon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        if !mon.0.is_null() {
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(mon, &mut info).as_bool() {
                let rc = info.rcWork;
                if rc.right > rc.left && rc.bottom > rc.top {
                    return (rc.left, rc.top, rc.right, rc.bottom);
                }
            }
        }
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(640);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(480);
        (vx, vy, vx + vw, vy + vh)
    }
}

#[cfg(test)]
mod tests {
    use crate::overlay::edit_scroll::plan_scrollable_edit_layout;
    use crate::overlay::ui::Ui;

    #[test]
    fn edit_window_planner_handles_normal_fullscreen_and_oversized_pins() {
        let ui = Ui::from_dpi(96);
        // 普通贴图：完整包住贴图与底部两行工具栏，不启用滚动条
        let normal = plan_scrollable_edit_layout(400, 300, Some((200, 120)), (0, 0, 1920, 1040), 520, 84, ui);
        assert!(!normal.is_scrollable());
        assert_eq!((normal.view_w, normal.view_h), (400, 300));
        assert!(normal.win_w as i32 <= 1920 && normal.win_h as i32 <= 1040);

        // 超长贴图（840x4800）：不再拒绝打开，转为 1:1 可垂直滚动视口
        let tall = plan_scrollable_edit_layout(840, 4800, Some((200, 120)), (0, 0, 1920, 1040), 520, 84, ui);
        assert!(tall.scrollable_y && !tall.scrollable_x);
        assert_eq!(tall.view_w, 840);
        assert!(tall.view_h < 4800 && tall.win_h as i32 <= 1040);

        // 超宽超长贴图（2400x2400）：双向 1:1 可滚动，严丝合缝落入工作区
        let huge = plan_scrollable_edit_layout(2400, 2400, None, (0, 0, 1920, 1040), 520, 84, ui);
        assert!(huge.scrollable_x && huge.scrollable_y);
        assert!(huge.win_w as i32 <= 1920 && huge.win_h as i32 <= 1040);
    }
}
