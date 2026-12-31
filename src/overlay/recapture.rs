// SPDX-License-Identifier: GPL-3.0-only
//! 再次截图与刷新底图（`F5`）：
//! - 「再次截图」键（默认 `Ctrl+Shift+1`）：把覆盖层**当前画面**当作新底图重新框选，
//!   用来截取本软件自己的界面（工具栏、选区、标注都在画面里，无窗口闪烁、无额外抓屏开销）。
//! - `F5`：短时隐藏覆盖层重新抓取底层桌面，更新 `original` / `dimmed` 并保留已有选区与标注。
//!
//! 「再次截图」快捷键由**覆盖层线程自己注册**：只在该窗口存活期间有效，覆盖层关闭 / 线程退出即失效；
//! 主线程不必维护生命周期，也不用跨线程找窗口句柄。

use tiny_skia::Pixmap;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, SetFocus, UnregisterHotKey};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, KillTimer, SW_HIDE, SW_SHOW, SetForegroundWindow, ShowWindow,
};

use super::geometry::SelRect;
use super::interaction::Phase;
use super::toolbar::tip;
use super::{Overlay, cancel_hint, surface};
use crate::editor::Document;

/// 热键 ID（覆盖层线程内的资源 id 空间：定时器占了 2 / 3，热键取 201；
/// 与主窗口的 `app::ID_HOTKEY_*` 互不相干，两者按线程归属不会冲突）。
pub(super) const HOTKEY_ID: i32 = 201;

/// 注册「再次截图」键（默认 `Ctrl+Shift+1`）。
/// 失败静默：这只是截图期间的便利键，被别的程序占用时退化成「取消后重新按截图键」，
/// 不该弹框打断正在进行的截图（`LOUPE_DEBUG=1` 时打印一行）。
pub(super) fn register(hwnd: HWND, key: u32, modifiers: u32) {
    // 未绑定（0）与鼠标键（RegisterHotKey 不支持）都不注册
    if key == crate::settings::UNBOUND || crate::app::mouse::is_mouse_key(key) {
        return;
    }
    let ok = unsafe { RegisterHotKey(Some(hwnd), HOTKEY_ID, crate::app::hotkey::mod_flags(modifiers), key) }.is_ok();
    if !ok && crate::app::mouse::debug_enabled() {
        eprintln!("[loupe] 再次截图键注册失败（{key:#x} + {modifiers}）：{}", unsafe {
            windows::Win32::Foundation::GetLastError().0
        });
    }
}

/// 注销（显式做一遍；线程退出时系统也会自动清理本线程注册的热键）。
pub(super) fn unregister(hwnd: HWND) {
    unsafe {
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_ID);
    }
}

impl Overlay {
    /// 再次截图：当前画面 → 新底图，清空选区 / 标注 / 面板，回到「框选」阶段。
    pub(super) fn on_recapture(&mut self) {
        if self.locked_selection {
            return; // 贴图编辑模式：选区锁定
        }
        self.series.size_input = None;
        self.reset_interaction();
        self.change_frame();
        self.captured_cursor = None;
        rebase(&mut self.original, &mut self.dimmed, &mut self.display);
        // `display` 已是暗图，首帧不必再从 `dimmed` 回贴（与 `init` 的首帧同理）
        self.first_paint = true;
        self.prime_mode_pill_at_cursor();
        let (w, h) = (self.display.width() as i32, self.display.height() as i32);
        self.repaint(SelRect { x: 0, y: 0, w, h });
        self.apply_cursor_now(self.hwnd);
    }

    /// 刷新屏幕底图（`F5`，PixPin 习惯）：短时隐藏覆盖层重抓桌面，替换 `original` / `dimmed`
    /// 并保留已有选区与标注，再一帧画好并恢复显示与焦点。
    pub(super) fn on_refresh_screen(&mut self) {
        if self.locked_selection {
            return;
        }
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
            let _ = DwmFlush();
        }
        let fresh_protected = crate::capture::protected::snapshot_protected_windows();
        let fresh = crate::capture::capture_virtual_screen();
        let (w, h) = (self.display.width() as i32, self.display.height() as i32);
        let full = SelRect { x: 0, y: 0, w, h };
        let replaced = match fresh {
            Ok(screen)
                if screen.width == self.original.width()
                    && screen.height == self.original.height()
                    && replace_frame(&screen.rgba, &mut self.original, &mut self.dimmed) =>
            {
                self.history_idx = None;
                self.history_live = None;
                self.change_frame();
                self.captured_cursor = super::cursor_capture::capture_live_cursor(screen.origin_x, screen.origin_y);
                self.capture.origin_x = screen.origin_x;
                self.capture.origin_y = screen.origin_y;
                self.protected_windows =
                    crate::capture::protected::to_canvas_coords(&fresh_protected, screen.origin_x, screen.origin_y);
                let _ = self.sync_protected_hint_state(None);
                true
            }
            _ => false,
        };
        if replaced {
            if self.selection.is_none() {
                let _ = self.snap.clear();
            }
            self.first_paint = false;
            let _ = self.draw_region(full);
        }
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOW);
            let _ = SetForegroundWindow(self.hwnd);
            let _ = SetFocus(Some(self.hwnd));
        }
        if replaced {
            self.present_region(full);
            if self.selection.is_none() {
                let mut pt = POINT::default();
                if unsafe { GetCursorPos(&mut pt) }.is_ok() {
                    let (cx, cy) = (pt.x - self.capture.origin_x, pt.y - self.capture.origin_y);
                    self.update_snap(cx, cy);
                    self.update_magnifier(cx, cy);
                    self.refresh_protected_hint(Some((cx, cy)), true);
                }
            }
        }
        if !replaced {
            self.show_notice_toast("屏幕刷新失败或布局已变化，已保留原画面");
        }
        self.apply_cursor_now(self.hwnd);
    }

    /// 清空交互状态（输入 / 面板 / 提示 / 取消待命 / 标注 / 选区），
    /// 回到「刚打开覆盖层、还没框选」的样子。工具、颜色、线宽等偏好保留。
    pub(super) fn reset_interaction(&mut self) {
        // 文本 / 序号输入：放弃未提交内容（与 Esc 取消输入一致），并重新禁用输入法
        if self.text_edit.take().is_some() {
            self.set_ime_enabled(false);
            self.doc.commit(false);
        }
        // 展开的面板与气泡直接丢弃（整屏重绘会一并擦掉），同时停掉两个一次性定时器
        self.popover = None;
        self.size_slider_drag = None;
        self.color_edit = false;
        self.color_edit_before = None;
        self.tip = tip::Tip::default();
        self.magnifier = super::magnifier::Magnifier::default();
        self.cancel_arm = None;
        self.cancel_hint = None;
        self.notice_toast = None;
        self.protected_windows.clear();
        self.active_protected_hint = None;
        self.active_protected_rect = None;
        self.quick_ocr = None;
        self.polyline_drawing = false;
        self.region_hist_idx = None;
        self.history_live = None;
        self.history_idx = None;
        self.next_number_override = None;
        unsafe {
            let _ = KillTimer(Some(self.hwnd), tip::TIMER_ID);
            let _ = KillTimer(Some(self.hwnd), cancel_hint::TIMER_ID);
            let _ = KillTimer(Some(self.hwnd), super::toast::NOTICE_TIMER_ID);
            let _ = KillTimer(Some(self.hwnd), super::magnifier::TIMER_ID);
            // 候选过渡：`snap` 已重建，定时器一并停（否则会空跑一帧）
            let _ = KillTimer(Some(self.hwnd), super::snap::ANIM_TIMER_ID);
        }
        // 标注与选区：全部清空，回到「框选」阶段
        self.doc = Document::new();
        // 新会话回到移动态（工具不记忆）
        self.mode = crate::editor::Mode::Move;
        self.draft = None;
        self.pending_click = None;
        self.down_started_draw = false;
        self.selected = None;
        self.ctrl_drag = None;
        self.obj_drag = None;
        self.drag = None;
        self.selection = None;
        self.clear_irregular_state();
        self.capture_mode = super::irregular::CaptureMode::Rect;
        self.mode_pill = None;
        self.mode_pill_hover = None;
        // 窗口吸附：旧候选作废（整屏重绘会一并擦掉）
        self.snap = super::snap::Snap::default();
        self.bar = None;
        self.phase = Phase::Adjusting;
        self.viewport = None;
        self.cancelled = true;
    }
}

/// 把当前画面当作新底图：`original ← display`（当时的屏幕画面）、
/// `dimmed = dim(original)`、`display ← dimmed`。
/// 三份缓冲原地复制，不新分配全屏内存；抽成无窗口依赖的纯函数便于单测。
fn rebase(original: &mut Pixmap, dimmed: &mut Pixmap, display: &mut Pixmap) {
    // 三份 pixmap 由同一次抓屏尺寸初始化、没有任何 resize 路径，尺寸必须一致；
    // 不齐时 copy_from_slice 会在窗口过程里 panic（= 进程 abort），故先断言。
    debug_assert_eq!(
        original.data().len(),
        display.data().len(),
        "再次截图：三份缓冲尺寸必须一致"
    );
    debug_assert_eq!(
        dimmed.data().len(),
        display.data().len(),
        "再次截图：三份缓冲尺寸必须一致"
    );
    original.data_mut().copy_from_slice(display.data());
    dimmed.data_mut().copy_from_slice(display.data());
    surface::dim_pixmap(dimmed, surface::dim_k());
    display.data_mut().copy_from_slice(dimmed.data());
}

/// 用新抓屏像素原地替换 `original` 与 `dimmed`（`F5` 刷新屏幕底图用）；
/// 尺寸不一致（例如期间改了显示器分辨率）时返回 `false` 保持原底图不崩溃。
fn replace_frame(rgba: &[u8], original: &mut Pixmap, dimmed: &mut Pixmap) -> bool {
    if rgba.len() != original.data().len() || rgba.len() != dimmed.data().len() {
        return false;
    }
    original.data_mut().copy_from_slice(rgba);
    dimmed.data_mut().copy_from_slice(rgba);
    surface::dim_pixmap(dimmed, surface::dim_k());
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use tiny_skia::Color;

    fn solid(w: u32, h: u32, c: [u8; 4]) -> Pixmap {
        let mut p = Pixmap::new(w, h).unwrap();
        p.fill(Color::from_rgba8(c[0], c[1], c[2], c[3]));
        p
    }

    /// 再次截图的核心语义：`original` 取「当时的屏幕画面」，`display` 变成它的暗图，
    /// 而且**只暗一次**（重复暗化会让每次再次截图都越来越黑）。
    #[test]
    fn rebase_uses_current_frame_once_dimmed() {
        let (w, h) = (4, 3);
        let mut original = solid(w, h, [10, 20, 30, 255]);
        let mut dimmed = solid(w, h, [0, 0, 0, 255]);
        let mut display = solid(w, h, [200, 100, 50, 255]);

        rebase(&mut original, &mut dimmed, &mut display);

        assert_eq!(&original.data()[0..4], &[200, 100, 50, 255], "底图应取屏幕画面");
        let k = surface::DIM_K;
        let expect = [
            ((200 * k) >> 8) as u8,
            ((100 * k) >> 8) as u8,
            ((50 * k) >> 8) as u8,
            255,
        ];
        assert_eq!(&dimmed.data()[0..4], &expect, "暗图应为原图乘 {k}/256");
        assert_eq!(display.data(), dimmed.data(), "display 必须等于暗图本身（只暗一次）");
        assert_ne!(&display.data()[0..3], &original.data()[0..3], "非选区应确实变暗");
    }

    /// `F5` 刷新底图：尺寸一致时替换原图并单次暗化；尺寸不一致时安全拒绝不改原缓冲。
    #[test]
    fn replace_frame_updates_original_and_dimmed_safely() {
        let mut original = solid(2, 2, [10, 20, 30, 255]);
        let mut dimmed = solid(2, 2, [0, 0, 0, 255]);
        let fresh = [120u8, 80, 40, 255].repeat(4);

        assert!(replace_frame(&fresh, &mut original, &mut dimmed));
        assert_eq!(&original.data()[0..4], &[120, 80, 40, 255]);
        let k = surface::DIM_K;
        assert_eq!(
            &dimmed.data()[0..4],
            &[
                ((120 * k) >> 8) as u8,
                ((80 * k) >> 8) as u8,
                ((40 * k) >> 8) as u8,
                255
            ]
        );
        assert!(
            !replace_frame(&[0u8; 4], &mut original, &mut dimmed),
            "尺寸不齐应安全返回 false"
        );
        assert_eq!(&original.data()[0..4], &[120, 80, 40, 255], "失败不应污染原底图");
    }
}
