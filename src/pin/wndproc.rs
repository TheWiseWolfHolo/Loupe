// SPDX-License-Identifier: GPL-3.0-only
//! 贴图窗口消息分发：拖动、边缘等比缩放、右键 ROI 框选、`Ctrl+拖动` OLE 拖出、
//! 滚轮缩放（含 `Alt+滚轮` 1% 微调、`Ctrl+滚轮` 透明度）、中键重置 100%、
//! 键盘快捷键路由（`keys`）、动图逐帧定时器与销毁清理。

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, VK_CONTROL, VK_SHIFT, VK_SNAPSHOT,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::dib::pin_from;
use super::keys::{classify_key, dispatch_esc_close, dispatch_key_action, held_modifiers, notify_border_toggled};
use super::roi::{ROI_DRAG_THRESHOLD, ResizeDrag};
use super::scroll::WHEEL_SCROLL_STEP_PX;
use super::window::ALPHA_STEP;

/// `Ctrl+左键` 启动 OLE 文件拖出的最小拖动距离（像素）。
const OLE_DRAG_THRESHOLD: i32 = 5;

/// 系统最小拖拽启动阈值（取 `SM_CXDRAG` 与 4px 的较大值）。
fn drag_start_threshold() -> i32 {
    unsafe { GetSystemMetrics(SM_CXDRAG).max(4) }
}

/// 贴图窗口鼠标滚轮动作分类（纯枚举，便于无窗口单测）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WheelAction {
    None,
    Scroll,
    Zoom,
    FineZoom,
    Opacity,
}

/// 纯函数：根据贴图身份（超长贴图 vs 普通贴图）、当前是否可滚动以及修饰键/锁定状态路由滚轮动作。
/// - 超长贴图（`is_tall_pin == true`）：
///   - `Ctrl+滚轮` 恒为 `Zoom`（即使缩到滚动条消失也不会突然跳变为透明度，可顺畅滚大还原）；
///   - `Ctrl+Alt+滚轮` 为 1% 微调缩放 `FineZoom`；
///   - `Alt+滚轮` 恒为 `Opacity`（各缩放倍率下始终一致）；
///   - 普通滚轮：有滚动范围时 `Scroll`，已缩至完整容纳时 `Zoom`（可直接滚大直至重新出现滚动条）。
/// - 普通贴图（`is_tall_pin == false`）：完整保留传统映射（`Ctrl` 透明度、`Alt` 1% 微调、普通缩放）。
pub(super) fn classify_pin_wheel(
    is_tall_pin: bool,
    is_scrollable: bool,
    ctrl: bool,
    alt: bool,
    shift: bool,
    locked: bool,
) -> WheelAction {
    if is_tall_pin {
        if ctrl && alt {
            if locked {
                WheelAction::None
            } else {
                WheelAction::FineZoom
            }
        } else if ctrl {
            if locked { WheelAction::None } else { WheelAction::Zoom }
        } else if alt {
            WheelAction::Opacity
        } else if !shift {
            if is_scrollable {
                WheelAction::Scroll
            } else if !locked {
                WheelAction::Zoom
            } else {
                WheelAction::None
            }
        } else {
            WheelAction::None
        }
    } else if ctrl {
        WheelAction::Opacity
    } else if locked {
        WheelAction::None
    } else if alt {
        WheelAction::FineZoom
    } else {
        WheelAction::Zoom
    }
}

/// 纯函数：判断当前光标相对按下点的曼哈顿距离是否达到拖拽启动死区阈值。
pub(super) fn exceeds_drag_deadzone(origin: (i32, i32), current: (i32, i32), threshold: i32) -> bool {
    let dx = (current.0 - origin.0).abs();
    let dy = (current.1 - origin.1).abs();
    dx.saturating_add(dy) >= threshold.max(1)
}

pub(super) unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let win = match unsafe { pin_from(hwnd) } {
        Some(w) => w,
        None => return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    };
    match msg {
        super::ocr_view::WM_PIN_OCR_RESULT => {
            win.on_ocr_reply(wparam.0 as u64);
            LRESULT(0)
        }
        super::tools::WM_PIN_TOAST => {
            win.on_async_toast();
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            win.on_scroll_mouse_leave();
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if let Some(drag) = win.resizing {
                win.apply_resize_cursor(drag.edge);
                return LRESULT(1);
            }
            if let Some(drag) = win.scroll.resizing {
                win.apply_resize_cursor(drag.edge);
                return LRESULT(1);
            }
            if !win.drag_armed
                && !win.dragging
                && !win.roi_dragging
                && !win.ocr_dragging()
                && win.drag_out_pending.is_none()
            {
                let (cx, cy) = unsafe { cursor_client_pos(hwnd) };
                if win.is_scrollable() && win.scroll_wants_arrow_cursor(cx, cy) {
                    unsafe {
                        if let Ok(h) = LoadCursorW(None, IDC_ARROW) {
                            let _ = SetCursor(Some(h));
                        }
                    }
                    return LRESULT(1);
                }
                let edge = if win.is_tall_pin() {
                    win.hit_scrollable_resize_edge(cx, cy)
                } else {
                    win.hit_resize_edge_at(cx, cy)
                };
                if let Some(edge) = edge {
                    win.apply_resize_cursor(edge);
                    return LRESULT(1);
                }
            }
            if win.ocr_active() {
                win.apply_ocr_cursor(alt_down());
                return LRESULT(1);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        // 单击：Ctrl+左键准备 OLE 文件拖出；滚动条优先接管；边缘命中进缩放；未按 Alt 时优先 OCR 选字；否则拖移贴图。
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
            win.esc_confirm_at = None;
            if ctrl_down() && !alt_down() {
                if win.private {
                    win.show_toast("私密贴图不生成临时文件");
                    return LRESULT(0);
                }
                win.drag_out_pending = Some(unsafe { cursor_pos() });
                let _ = unsafe { SetCapture(hwnd) };
                return LRESULT(0);
            }
            if !alt_down() && win.on_scroll_lbutton_down(x, y) {
                return LRESULT(0);
            }
            if !alt_down() {
                if win.is_tall_pin() {
                    if let Some(edge) = win.hit_scrollable_resize_edge(x, y) {
                        win.start_scrollable_resize(edge, unsafe { cursor_pos() }, unsafe { window_rect(hwnd) });
                        let _ = unsafe { SetCapture(hwnd) };
                        win.apply_resize_cursor(edge);
                        return LRESULT(0);
                    }
                } else if let Some(edge) = win.hit_resize_edge_at(x, y) {
                    win.resizing = Some(ResizeDrag {
                        edge,
                        start_cursor: unsafe { cursor_pos() },
                        start_rect: unsafe { window_rect(hwnd) },
                    });
                    let _ = unsafe { SetCapture(hwnd) };
                    win.apply_resize_cursor(edge);
                    return LRESULT(0);
                }
            }
            if !alt_down() && win.ocr_active() && win.ocr_lbutton_down(x, y) {
                if win.ocr_dragging() {
                    let _ = unsafe { SetCapture(hwnd) };
                }
                return LRESULT(0);
            }
            if win.locked {
                return LRESULT(0);
            }
            win.drag_armed = true;
            win.dragging = false;
            win.drag_cursor = unsafe { cursor_pos() };
            win.shake.reset_drag();
            let rect = unsafe { window_rect(hwnd) };
            win.win_origin = (rect.left, rect.top);
            let _ = unsafe { SetCapture(hwnd) };
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
            let lbtn = wparam.0 as u32 & 0x1 != 0;
            if win.on_scroll_mouse_move(x, y, lbtn) {
                return LRESULT(0);
            }
            if let Some((sx, sy)) = win.drag_out_pending {
                if lbtn {
                    let (cx, cy) = unsafe { cursor_pos() };
                    if (cx - sx).abs() > OLE_DRAG_THRESHOLD || (cy - sy).abs() > OLE_DRAG_THRESHOLD {
                        win.drag_out_pending = None;
                        let _ = unsafe { ReleaseCapture() };
                        enum DragAction {
                            MissingFile,
                            Existing(std::path::PathBuf),
                            Exported(tiny_skia::Pixmap),
                            None,
                        }
                        let action = if let Some(path) = win.file_path.clone() {
                            if !path.exists() {
                                DragAction::MissingFile
                            } else {
                                DragAction::Existing(path)
                            }
                        } else {
                            win.finalize_preview();
                            match win.export_content() {
                                Some(pm) => DragAction::Exported(pm),
                                None => DragAction::None,
                            }
                        };
                        // 结束 `&mut PinWindow` 借用后再进入 `SHDoDragDrop` 嵌套消息循环，杜绝可变别名 UB / UAF
                        match action {
                            DragAction::MissingFile => {
                                if let Some(w) = unsafe { pin_from(hwnd) } {
                                    w.show_toast("文件或文件夹已不存在");
                                }
                            }
                            DragAction::Existing(path) => {
                                let _ = super::drag_out::drag_existing_file(hwnd, &path);
                            }
                            DragAction::Exported(pm) => {
                                let _ = super::drag_out::start_file_drag(hwnd, &pm);
                            }
                            DragAction::None => {}
                        }
                        return LRESULT(0);
                    }
                } else {
                    win.drag_out_pending = None;
                    let _ = unsafe { ReleaseCapture() };
                }
            } else if win.scroll.resizing.is_some() {
                if lbtn {
                    let (cx, cy) = unsafe { cursor_pos() };
                    win.update_scrollable_resize(cx, cy);
                } else {
                    let _ = unsafe { ReleaseCapture() };
                    win.finish_scrollable_resize();
                }
            } else if win.resizing.is_some() {
                if lbtn {
                    let (cx, cy) = unsafe { cursor_pos() };
                    win.update_edge_resize(cx, cy);
                } else {
                    let _ = unsafe { ReleaseCapture() };
                    win.finish_edge_resize();
                }
            } else if win.drag_armed || win.dragging {
                if lbtn {
                    let cur = unsafe { cursor_pos() };
                    if !win.dragging && exceeds_drag_deadzone(win.drag_cursor, cur, drag_start_threshold()) {
                        win.dragging = true;
                    }
                    if win.dragging {
                        let nx = win.win_origin.0 + (cur.0 - win.drag_cursor.0);
                        let ny = win.win_origin.1 + (cur.1 - win.drag_cursor.1);
                        let _ = unsafe {
                            SetWindowPos(
                                hwnd,
                                Some(win.topmost_hwnd()),
                                nx,
                                ny,
                                0,
                                0,
                                SWP_NOSIZE | SWP_NOACTIVATE,
                            )
                        };
                        if win.shake.feed(cur.0, super::monotonic_ms()) {
                            super::on_pin_shake(hwnd);
                        }
                    }
                } else {
                    win.drag_armed = false;
                    win.dragging = false;
                    win.shake.reset_drag();
                    let _ = unsafe { ReleaseCapture() };
                }
            } else if let Some((sx, sy)) = win.rbtn_down {
                if wparam.0 as u32 & 0x2 != 0 {
                    win.roi_drag_cur = (x, y);
                    if !win.roi_dragging && ((x - sx).abs() > ROI_DRAG_THRESHOLD || (y - sy).abs() > ROI_DRAG_THRESHOLD)
                    {
                        win.roi_dragging = true;
                    }
                    if win.roi_dragging {
                        let _ = win.rebind();
                    }
                }
            } else if win.ocr_active() {
                if win.ocr_dragging() && !lbtn {
                    let _ = win.ocr_lbutton_up();
                    let _ = unsafe { ReleaseCapture() };
                } else {
                    win.ocr_mouse_move(x, y, alt_down());
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if win.on_scroll_lbutton_up() {
                // 已释放捕获并同步渐隐
            } else if win.drag_out_pending.take().is_some() {
                let _ = unsafe { ReleaseCapture() };
            } else if win.scroll.resizing.is_some() {
                let _ = unsafe { ReleaseCapture() };
                win.finish_scrollable_resize();
            } else if win.resizing.is_some() {
                let _ = unsafe { ReleaseCapture() };
                win.finish_edge_resize();
            } else if win.drag_armed || win.dragging {
                win.drag_armed = false;
                win.dragging = false;
                win.shake.reset_drag();
                let _ = unsafe { ReleaseCapture() };
            } else if win.ocr_active() && win.ocr_lbutton_up() {
                let _ = unsafe { ReleaseCapture() };
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            if HWND(lparam.0 as *mut _) != hwnd {
                win.drag_armed = false;
                win.dragging = false;
                win.shake.reset_drag();
                win.drag_out_pending = None;
                if win.resizing.is_some() {
                    win.finish_edge_resize();
                }
                let had_roi = win.roi_dragging;
                win.rbtn_down = None;
                win.roi_dragging = false;
                win.on_scroll_capture_changed();
                if win.ocr_dragging() {
                    let _ = win.ocr_lbutton_up();
                }
                if had_roi {
                    let _ = win.rebind();
                }
            }
            LRESULT(0)
        }
        // 双击：滚动条命中仍按点击处理；OCR 激活且未按 Alt 时优先双击选整行/整段；否则按设置为缩略图折叠（默认）或关闭（锁定时阻止误关）
        WM_LBUTTONDBLCLK => {
            let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
            if !alt_down() && win.on_scroll_lbutton_down(x, y) {
                return LRESULT(0);
            }
            if !alt_down() && win.ocr_active() && win.ocr_dblclick(x, y) {
                return LRESULT(0);
            }
            if win.bar_clicked_just_now() {
                return LRESULT(0);
            }
            if win.is_file_card() && !win.is_collapsed() {
                win.open_file_card();
                return LRESULT(0);
            }
            if super::double_click_thumbnail() {
                win.toggle_collapse();
            } else if win.locked {
                win.show_toast("贴图已锁定，按 L 解锁");
            } else {
                let _ = unsafe { post_close(hwnd) };
            }
            LRESULT(0)
        }
        WM_RBUTTONDOWN => {
            if !win.is_collapsed() {
                let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                win.rbtn_down = Some((x, y));
                win.roi_drag_cur = (x, y);
                win.roi_dragging = false;
                let _ = unsafe { SetCapture(hwnd) };
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
            let start = win.rbtn_down.take();
            let was_roi = win.roi_dragging;
            win.roi_dragging = false;
            if start.is_some() {
                let _ = unsafe { ReleaseCapture() };
            }
            if was_roi && let Some(sp) = start {
                let sy = win.viewport_scroll_y();
                win.roi_crop = super::roi::client_points_to_raw_roi(
                    (sp.0, sp.1 + sy),
                    (x, y + sy),
                    win.pad,
                    win.scale(),
                    win.raw.width(),
                    win.raw.height(),
                );
                if win.roi_crop.is_some() {
                    win.show_toast("已框选区域 (R 局部缩略 / 右键裁剪)");
                } else {
                    let _ = win.rebind();
                }
            } else {
                // 结束 `&mut PinWindow` 借用后再弹出自绘右键菜单嵌套循环，杜绝别名 UB / UAF
                super::menu::on_context_menu(hwnd);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = (wparam.0 >> 16) as u16 as i16;
            if !ctrl_down() && !alt_down() && win.ocr_active_interactive() {
                let (cx, cy) = unsafe { cursor_client_pos(hwnd) };
                if win.ocr_mouse_wheel(cx, cy, delta) {
                    return LRESULT(0);
                }
            }
            match classify_pin_wheel(
                win.is_tall_pin(),
                win.is_scrollable(),
                ctrl_down(),
                alt_down(),
                shift_down(),
                win.locked,
            ) {
                WheelAction::Scroll => win.scroll_by_wheel(delta),
                WheelAction::Zoom => {
                    let step = f32::from(crate::settings::tuning::get().pin.zoom_step) / 100.0;
                    win.rescale_preview((1.0 + step).powf((delta as f32 / 120.0).clamp(-12.0, 12.0)));
                }
                WheelAction::FineZoom => {
                    let steps = if delta.unsigned_abs() >= 120 {
                        (delta as f32 / 120.0).round().clamp(-5.0, 5.0)
                    } else {
                        delta.signum() as f32
                    };
                    win.rescale_fine_step(steps * 0.01);
                }
                WheelAction::Opacity => {
                    win.adjust_alpha(if delta > 0 { ALPHA_STEP } else { -ALPHA_STEP });
                }
                WheelAction::None => {}
            }
            LRESULT(0)
        }
        WM_TIMER => {
            match wparam.0 {
                super::zoom::TIMER_FINAL => win.finalize_preview(),
                super::ocr_view::TIMER_OCR_FLASH => win.on_ocr_flash_expired(),
                super::tools::TIMER_TOAST => win.on_toast_expired(),
                super::anim::TIMER_ANIM => win.on_anim_tick(),
                super::scroll::TIMER_SCROLL_FADE => win.on_scroll_fade_tick(),
                _ => {}
            }
            LRESULT(0)
        }
        // Alt+字母产生 WM_SYSKEYDOWN：自定义边框快捷键与 Alt+C 取色需两者都收，未消费的 WM_SYSKEYDOWN 交回系统
        WM_SYSKEYDOWN | WM_KEYDOWN => {
            let vk = wparam.0 as u32;
            let key_down = msg == WM_KEYDOWN;
            let not_repeat = (lparam.0 as u32 >> 30) & 1 == 0;
            let first_press = key_down && not_repeat;
            let mods = held_modifiers();

            if msg == WM_SYSKEYDOWN && vk == 0x12 && win.ocr_active() {
                win.apply_ocr_cursor(true);
            }
            if first_press && vk == 0x43 && mods == 4 {
                if !win.copy_file_card_path() && !win.copy_full_text_if_card() {
                    win.copy_all_or_start_ocr();
                }
                return LRESULT(0);
            }
            if key_down && (win.ocr_active_interactive() || win.is_ocr_quiet()) && win.ocr_keydown(vk, mods) {
                return LRESULT(0);
            }
            if not_repeat
                && let (bk, bm) = super::border_key()
                && bk != 0
                && vk == bk
                && mods == bm
            {
                let _ = unsafe { notify_border_toggled() };
                return LRESULT(0);
            }
            if msg == WM_SYSKEYDOWN {
                if let Some(action) = classify_key(vk, mods, not_repeat) {
                    dispatch_key_action(win, hwnd, action);
                    return LRESULT(0);
                }
                return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            }
            if key_down {
                if win.is_scrollable() && !win.ocr_active_interactive() && mods == 0 {
                    let page = (win.viewport_size().1 as i32 - 48).max(WHEEL_SCROLL_STEP_PX);
                    match vk {
                        0x26 => {
                            win.scroll_by_pixels(-WHEEL_SCROLL_STEP_PX);
                            return LRESULT(0);
                        }
                        0x28 => {
                            win.scroll_by_pixels(WHEEL_SCROLL_STEP_PX);
                            return LRESULT(0);
                        }
                        0x21 => {
                            win.scroll_by_pixels(-page);
                            return LRESULT(0);
                        }
                        0x22 => {
                            win.scroll_by_pixels(page);
                            return LRESULT(0);
                        }
                        0x24 => {
                            win.scroll_to(0);
                            return LRESULT(0);
                        }
                        0x23 => {
                            win.scroll_to(win.scroll.max_scroll_y);
                            return LRESULT(0);
                        }
                        _ => {}
                    }
                }
                if let Some(action) = classify_key(vk, mods, first_press) {
                    if vk == 0x1B && mods == 0 {
                        dispatch_esc_close(win, hwnd);
                    } else {
                        dispatch_key_action(win, hwnd, action);
                    }
                    return LRESULT(0);
                }
                if !win.locked
                    && let Some((dx, dy)) = crate::app::hotkey::arrow_step(vk, mods & 4 != 0)
                {
                    let rect = unsafe { window_rect(hwnd) };
                    let _ = unsafe {
                        SetWindowPos(
                            hwnd,
                            Some(win.topmost_hwnd()),
                            rect.left + dx,
                            rect.top + dy,
                            0,
                            0,
                            SWP_NOSIZE | SWP_NOACTIVATE,
                        )
                    };
                }
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        // PrintScreen 系统只派发松键消息、没有 WM_KEYDOWN：绑定到它时在松键时触发（#67）
        WM_KEYUP if (wparam.0 as u32) == VK_SNAPSHOT.0 as u32 => {
            let (bk, bm) = super::border_key();
            if bk == VK_SNAPSHOT.0 as u32 && held_modifiers() == bm {
                let _ = unsafe { notify_border_toggled() };
            } else {
                return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            }
            LRESULT(0)
        }
        WM_KEYUP | WM_SYSKEYUP if (wparam.0 as u32) == 0x12 && win.ocr_active() => {
            win.apply_ocr_cursor(false);
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_MBUTTONDOWN | WM_XBUTTONDOWN => {
            let mut handled_border = false;
            if let Some(vk) = crate::app::mouse::message_vk(msg, wparam.0)
                && let (bk, bm) = super::border_key()
                && bk == vk
                && held_modifiers() == bm
            {
                let _ = unsafe { notify_border_toggled() };
                handled_border = true;
            }
            if !handled_border && msg == WM_MBUTTONDOWN && !win.locked && !win.is_collapsed() {
                use crate::settings::tuning::PinMiddleClick;
                match crate::settings::tuning::get().pin.middle_click {
                    PinMiddleClick::Reset => win.reset_scale_100(),
                    PinMiddleClick::Close => {
                        let _ = unsafe { post_close(hwnd) };
                    }
                    PinMiddleClick::Nothing => {}
                }
            }
            LRESULT(1)
        }
        WM_CLOSE => {
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_NCDESTROY => unsafe {
            let _ = KillTimer(Some(hwnd), super::zoom::TIMER_FINAL);
            let _ = KillTimer(Some(hwnd), super::ocr_view::TIMER_OCR_FLASH);
            let _ = KillTimer(Some(hwnd), super::tools::TIMER_TOAST);
            let _ = KillTimer(Some(hwnd), super::anim::TIMER_ANIM);
            let _ = KillTimer(Some(hwnd), super::scroll::TIMER_SCROLL_FADE);
            crate::ocr::discard_replies(hwnd);
            super::tools::discard_pending_toast(hwnd);
            if let Some(mut win) = super::dib::take_pin_box(hwnd) {
                if !win.destroy_without_history && !win.private {
                    let (cx, cy, _, _) = win.content_screen_rect();
                    let layers = win.can_store_layers();
                    let raw = std::mem::replace(
                        if layers { &mut win.clean_raw } else { &mut win.raw },
                        tiny_skia::Pixmap::new(1, 1).unwrap(),
                    );
                    let objects = if layers {
                        std::mem::take(&mut win.annotations)
                    } else {
                        Vec::new()
                    };
                    super::history::record_closed(raw, cx, cy, objects);
                }
                drop(win);
            }
            super::unregister_hwnd(hwnd);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        },
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn alt_down() -> bool {
    unsafe { GetKeyState(0x12) < 0 }
}

fn ctrl_down() -> bool {
    unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 }
}

fn shift_down() -> bool {
    unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 }
}

unsafe fn post_close(hwnd: HWND) -> windows_core::Result<()> {
    unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) }
}

unsafe fn window_rect(hwnd: HWND) -> RECT {
    unsafe {
        let mut r = RECT::default();
        let _ = GetWindowRect(hwnd, &mut r);
        r
    }
}

unsafe fn cursor_pos() -> (i32, i32) {
    unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        (pt.x, pt.y)
    }
}

unsafe fn cursor_client_pos(hwnd: HWND) -> (i32, i32) {
    unsafe {
        let (cx, cy) = cursor_pos();
        let r = window_rect(hwnd);
        (cx - r.left, cy - r.top)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manhattan_drag_deadzone_filters_click_jitter_and_starts_at_threshold() {
        let origin = (500, 300);
        // 4px 阈值内轻微手抖不触发拖拽
        assert!(!exceeds_drag_deadzone(origin, (500, 300), 4));
        assert!(!exceeds_drag_deadzone(origin, (501, 300), 4));
        assert!(!exceeds_drag_deadzone(origin, (501, 301), 4));
        assert!(!exceeds_drag_deadzone(origin, (498, 299), 4));

        // 达到曼哈顿距离 4px（轴向或对角）立即进入拖拽
        assert!(exceeds_drag_deadzone(origin, (504, 300), 4));
        assert!(exceeds_drag_deadzone(origin, (500, 296), 4));
        assert!(exceeds_drag_deadzone(origin, (502, 302), 4));
        assert!(exceeds_drag_deadzone(origin, (498, 298), 4));

        // 高 DPI 下更高系统阈值同样严格生效
        assert!(!exceeds_drag_deadzone(origin, (504, 303), 8));
        assert!(exceeds_drag_deadzone(origin, (504, 304), 8));
    }

    #[test]
    fn classify_pin_wheel_keeps_tall_pin_ctrl_zoom_consistent_even_after_shrinking() {
        // 超长贴图可滚动时：普通滚轮滚动、Ctrl 缩放、Ctrl+Alt 1% 微调、Alt 透明度
        assert_eq!(
            classify_pin_wheel(true, true, false, false, false, false),
            WheelAction::Scroll
        );
        assert_eq!(
            classify_pin_wheel(true, true, true, false, false, false),
            WheelAction::Zoom
        );
        assert_eq!(
            classify_pin_wheel(true, true, true, true, false, false),
            WheelAction::FineZoom
        );
        assert_eq!(
            classify_pin_wheel(true, true, false, true, false, false),
            WheelAction::Opacity
        );
        assert_eq!(
            classify_pin_wheel(true, true, false, false, true, false),
            WheelAction::None
        );

        // 超长贴图缩小至不再出现滚动条（is_scrollable == false）：
        // Ctrl+Wheel 必须依然保持 Zoom（绝不跳变成 Opacity），普通 Wheel 也顺滑放大还原，Alt+Wheel 恒为 Opacity
        assert_eq!(
            classify_pin_wheel(true, false, true, false, false, false),
            WheelAction::Zoom
        );
        assert_eq!(
            classify_pin_wheel(true, false, true, true, false, false),
            WheelAction::FineZoom
        );
        assert_eq!(
            classify_pin_wheel(true, false, false, false, false, false),
            WheelAction::Zoom
        );
        assert_eq!(
            classify_pin_wheel(true, false, false, true, false, false),
            WheelAction::Opacity
        );

        // 锁定时超长贴图仍允许滚动与透明度，禁止缩放
        assert_eq!(
            classify_pin_wheel(true, true, false, false, false, true),
            WheelAction::Scroll
        );
        assert_eq!(
            classify_pin_wheel(true, false, true, false, false, true),
            WheelAction::None
        );
        assert_eq!(
            classify_pin_wheel(true, false, false, false, false, true),
            WheelAction::None
        );
        assert_eq!(
            classify_pin_wheel(true, false, false, true, false, true),
            WheelAction::Opacity
        );

        // 普通贴图 100% 保留经典映射：Ctrl 透明度、Alt 1% 微调、普通缩放
        assert_eq!(
            classify_pin_wheel(false, false, true, false, false, false),
            WheelAction::Opacity
        );
        assert_eq!(
            classify_pin_wheel(false, false, false, true, false, false),
            WheelAction::FineZoom
        );
        assert_eq!(
            classify_pin_wheel(false, false, false, false, false, false),
            WheelAction::Zoom
        );
        assert_eq!(
            classify_pin_wheel(false, false, false, false, false, true),
            WheelAction::None
        );
        assert_eq!(
            classify_pin_wheel(false, false, true, false, false, true),
            WheelAction::Opacity
        );
    }
}
