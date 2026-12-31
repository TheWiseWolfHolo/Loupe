// SPDX-License-Identifier: GPL-3.0-only
//! 覆盖层窗口过程：消息分发。修饰键状态（Ctrl/Shift/空格）与 IME 读取在 `keys`。

mod keydown;
mod keys;
mod savekeys;

pub(super) use keys::{alt_down, ctrl_down, ime_string, lbutton_down, shift_down, space_down, win_down};

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};
use windows::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VK_SNAPSHOT};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::Overlay;
use super::cancel_hint;
use super::geometry::SelRect;
use super::quicksave::{self};
use super::toast;

/// 自定义消息：显示后异步设置前台与输入焦点。
/// `SetForegroundWindow` 在窗口刚显示时同步调用会阻塞至 ~45ms（前台锁定），
/// 改到消息循环里执行，让画面先出现（性能）。
pub(super) const WM_FOCUS_OVERLAY: u32 = WM_APP + 1;

/// 控件级捕捉滚轮爬层级的最小步进间隔，防止无阻尼滚轮或触控板一划连跳多级。
const CLIMB_SNAP_THROTTLE: Duration = Duration::from_millis(45);

/// 自定义消息：UIA worker 有回包了（控件级捕捉）。
/// worker 线程不碰任何 `Overlay` 状态，只投递这个信号，状态在主线程取。
pub(super) const WM_SNAP_RESULT: u32 = WM_APP + 4;

pub(super) unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    // 窗口销毁（DestroyWindow 同步发送，不经消息队列）：必须 PostQuitMessage(0)
    // 让消息循环的 GetMessageW 返回 0 并退出，否则覆盖层线程永久阻塞在消息循环，
    // Overlay（含 4 份全屏位图）永不释放，每次截图都泄漏一份（实测每张 +57MB）。
    if msg == WM_DESTROY {
        crate::ocr::discard_replies(hwnd);
        unsafe {
            PostQuitMessage(0);
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
    }
    let Some(overlay) = app_from(hwnd) else {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };
    // 保存中的底图和标注必须与提交版本相同。只放行显示、焦点和完成通知。
    if overlay.quick.pending.is_some()
        && matches!(
            msg,
            WM_CLOSE
                | WM_HOTKEY
                | WM_KEYDOWN
                | WM_SYSKEYDOWN
                | WM_CHAR
                | WM_LBUTTONDOWN
                | WM_LBUTTONUP
                | WM_LBUTTONDBLCLK
                | WM_RBUTTONDOWN
                | WM_RBUTTONUP
                | WM_MOUSEWHEEL
                | WM_MBUTTONDOWN
                | WM_XBUTTONDOWN
                | WM_KEYUP
                | WM_MOUSEMOVE
        )
    {
        return LRESULT(0);
    }
    if msg == super::ocr_view::WM_OCR_RESULT {
        overlay.on_ocr_reply(wparam.0 as u64);
        return LRESULT(0);
    }
    if msg == super::blur_bar::WM_AUTO_MOSAIC_RESULT {
        overlay.on_auto_mosaic_reply(wparam.0 as u64);
        return LRESULT(0);
    }
    if msg == super::quick_export::WM_QUICK_OCR_EXPORT {
        overlay.on_quick_ocr_export_reply(wparam.0 as u64);
        return LRESULT(0);
    }
    if overlay.ocr_handle_msg(hwnd, msg, wparam, lparam) {
        overlay.refresh_protected_hint(None, true);
        return LRESULT(0);
    }
    match msg {
        WM_LBUTTONDOWN => {
            if overlay.series.size_input.take().is_some() {
                overlay.on_notice_toast_timer();
            }
            let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
            // 任何左键动作都解除取消待命
            overlay.clear_cancel_arm();
            // 按下即隐藏悬浮提示：拖拽时气泡不应挡住标注
            overlay.hide_tip();
            overlay.on_lbutton_down(x, y);
            overlay.refresh_protected_hint(Some((x, y)), true);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
            overlay.begin_repaint_batch();
            if overlay.selection.is_none() {
                overlay.sync_ui_for_point(x, y, true);
            }
            overlay.on_mouse_move(x, y);
            // 窗口吸附：没有选区时高亮光标下的窗口矩形。
            // 只有候选真的变了才重绘；不做时间节流（迟滞 vs. 帧开销已在 ADR 里权衡）
            overlay.update_snap(x, y);
            // 字体面板悬停高亮
            overlay.on_font_list_hover(x, y);
            // 线型下拉悬停高亮
            overlay.on_line_menu_hover(x, y);
            // 徽标形态下拉悬停高亮
            overlay.on_badge_menu_hover(x, y);
            // 新版工具栏弹出菜单与浮层悬停高亮
            overlay.on_toolbar_popover_hover(x, y);
            // 外置浮动滚动条悬停高亮
            overlay.on_edit_scroll_hover(x, y);
            // 智能打码候选细框悬停高亮与类别标签
            overlay.on_smart_mask_hover(x, y);
            // 光标随鼠标位置变：顶部模式胶囊优先手型，其余按手柄/对象/绘制态判定
            if !overlay.apply_mode_pill_cursor_at(x, y) {
                overlay.apply_cursor_at(x, y);
            }
            // 悬浮提示：悬停目标变化时重设定时器
            overlay.on_tip_hover(x, y);
            // 像素放大镜与取色器：选区前或拖拽调边期间跟随光标
            overlay.update_magnifier(x, y);
            // 防截屏保护窗口提示：悬停或选区重合时在当前显示器顶部居中提示，移出即时清除
            overlay.refresh_protected_hint(Some((x, y)), true);
            // 顶部选区模式胶囊：跨屏跟随与悬停高亮
            overlay.refresh_mode_pill(Some((x, y)), true);
            overlay.end_repaint_batch();
            LRESULT(0)
        }
        // 定时器全靠 wparam 区分用途（ID 唯一性由 `tests::timer_ids_are_unique` 守门）：
        // 提示 2 / 二次确认 3 / 淡入 4 / 候选框过渡 5 / 快速保存提示 6 / 放大镜 20
        WM_TIMER => {
            match wparam.0 {
                id if id == super::toolbar::tip::TIMER_ID => overlay.on_tip_timer(),
                id if id == cancel_hint::TIMER_ID => overlay.on_cancel_timer(),
                id if id == toast::NOTICE_TIMER_ID => overlay.on_notice_toast_timer(),
                id if id == super::fade::TIMER_ID => overlay.on_fade_timer(),
                id if id == super::snap::ANIM_TIMER_ID => overlay.on_snap_anim_timer(),
                id if id == super::magnifier::TIMER_ID => overlay.on_magnifier_timer(),
                id if id == super::agent_pick::TIMER_ID => {
                    overlay.cancel_agent_pick(crate::agent::ErrorCode::Timeout, "框选超时");
                }
                id if id == super::edit_scroll::FADE_TIMER_ID => overlay.on_edit_scroll_fade_timer(),
                id if id == super::edit_scroll::EDGE_SCROLL_TIMER_ID => overlay.on_edge_scroll_timer(),
                _ => return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
            }
            LRESULT(0)
        }
        // 快速保存回包：后台线程写完盘了
        quicksave::WM_QUICK_SAVED => {
            overlay.on_quick_saved();
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if overlay.drag.is_some()
                || overlay.snap.pending.is_some()
                || overlay.pending_click.is_some()
                || overlay.obj_drag.is_some()
                || overlay.ctrl_drag.is_some()
                || (overlay.draft.is_some() && !overlay.polyline_drawing)
            {
                let x = lparam.0 as i16 as i32;
                let y = (lparam.0 >> 16) as i16 as i32;
                overlay.on_mouse_move(x, y);
            }
            overlay.on_lbutton_up();
            overlay.sync_magnifier_visibility();
            overlay.refresh_protected_hint(None, true);
            overlay.refresh_mode_pill(None, true);
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            // lparam 为屏幕坐标（非客户区），转覆盖层坐标由 on_mouse_wheel 完成
            let sx = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
            let sy = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
            let delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16; // ±120 单位
            // 字体面板上的滚轮用于滚动列表；取色面板上滚轮不调节字号
            let (ox, oy) = (sx - overlay.capture.origin_x, sy - overlay.capture.origin_y);
            // 滚轮也是用户新动作，解除取消待命
            overlay.clear_cancel_arm();
            // 控件级捕捉：候选窗口上有控件层级时，滚轮改为爬层级；
            // 可滚动长图编辑模式：裸滚轮 / Shift+滚轮平滑滚动视口（拖拽途中即时同步终点），
            // Alt+滚轮调粗细字号、Ctrl+滚轮调不透明度。
            if !overlay.on_font_list_wheel(ox, oy, delta)
                && !overlay.on_toolbar_wheel(ox, oy, delta, shift_down())
                && !overlay.over_color_panel(ox, oy)
                && !overlay.over_line_menu(ox, oy)
                && !overlay.over_badge_menu(ox, oy)
                && !overlay.climb_snap(delta > 0, Instant::now(), CLIMB_SNAP_THROTTLE)
                && !overlay.on_edit_scroll_wheel(ox, oy, delta, ctrl_down(), shift_down(), alt_down())
            {
                overlay.on_mouse_wheel(sx, sy, delta, ctrl_down(), shift_down());
            }
            LRESULT(0)
        }
        // 水平滚轮 / 触控板双指横滑（WM_MOUSEHWHEEL）
        WM_MOUSEHWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16;
            overlay.clear_cancel_arm();
            let _ = overlay.on_edit_scroll_hwheel(delta);
            LRESULT(0)
        }
        // 鼠标捕获被外部窗口抢走时立即收尾拖拽与自动滚动定时器
        WM_CAPTURECHANGED => {
            overlay.on_edit_scroll_capture_lost();
            LRESULT(0)
        }
        // 右键：折线绘制中结束当前折线；右键点击橡皮擦一键清空；右键分组按钮展开下拉；否则分层取消
        WM_RBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
            let hit = overlay.bar.as_ref().and_then(|b| b.hit(x, y));
            if overlay.polyline_drawing {
                overlay.finish_polyline();
            } else if hit == Some(super::toolbar::Action::Eraser) {
                overlay.clear_all_annotations();
            } else if let Some(super::toolbar::Action::ToolGroup(g) | super::toolbar::Action::ToolGroupMenu(g)) = hit {
                overlay.toggle_tool_menu(g);
            } else if let Some(super::toolbar::Action::Ocr | super::toolbar::Action::OcrMenu) = hit {
                overlay.toggle_ocr_menu();
            } else if !overlay.try_cancel_irregular(cancel_hint::KEY_RBUTTON) {
                overlay.on_cancel(cancel_hint::KEY_RBUTTON);
            }
            overlay.refresh_protected_hint(Some((x, y)), true);
            LRESULT(0)
        }
        // 双击：命中对象 → 编辑文本 / 恢复直线；否则选区空白内双击 = 完成截图
        WM_LBUTTONDBLCLK => {
            let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
            overlay.on_lbutton_dblclick(x, y);
            LRESULT(0)
        }
        // 再次截图：本线程只注册了这一个全局热键（`recapture::register`）
        WM_HOTKEY => {
            overlay.on_recapture();
            LRESULT(0)
        }
        // 主动绘制，不靠系统擦除；只重绘无效区域
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            unsafe {
                let _ = BeginPaint(hwnd, &mut ps);
            }
            let rc = ps.rcPaint;
            let w = overlay.display.width() as i32;
            let h = overlay.display.height() as i32;
            let x0 = rc.left.clamp(0, w);
            let y0 = rc.top.clamp(0, h);
            let x1 = rc.right.clamp(0, w);
            let y1 = rc.bottom.clamp(0, h);
            if x1 > x0 && y1 > y0 {
                overlay.present_region(SelRect {
                    x: x0,
                    y: y0,
                    w: x1 - x0,
                    h: y1 - y0,
                });
            }
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        // 显示后的异步焦点：避开 SetForegroundWindow 的前台锁定阻塞
        WM_FOCUS_OVERLAY => {
            unsafe {
                let _ = SetForegroundWindow(hwnd);
                let _ = SetFocus(Some(hwnd));
            }
            LRESULT(0)
        }
        // 控件级捕捉回包：worker 算完了，主线程取结果并细化候选
        WM_SNAP_RESULT => {
            overlay.on_uia_reply();
            LRESULT(0)
        }
        // 光标形状随鼠标位置决定（手柄方向 / 对象移动 / 十字），见 `cursor::cursor_at`
        WM_SETCURSOR => {
            if !overlay.apply_mode_pill_cursor(hwnd) {
                overlay.apply_cursor_now(hwnd);
            }
            LRESULT(1)
        }
        // 键盘分发（含保存组合键与 Alt 组合）：见 `keydown`
        WM_KEYDOWN => {
            let res = keydown::on_keydown(overlay, hwnd, wparam, lparam);
            overlay.refresh_protected_hint(None, true);
            res
        }
        WM_SYSKEYDOWN => {
            let res = keydown::on_syskeydown(overlay, hwnd, msg, wparam, lparam);
            overlay.refresh_protected_hint(None, true);
            res
        }
        // 文本字符：普通字符经 TranslateMessage 转 WM_CHAR；IME 候选经组合消息
        WM_CHAR => {
            if overlay.is_editing_text() {
                overlay.on_text_char(wparam.0 as u16);
            }
            LRESULT(0)
        }
        // 中文 IME：组合开始前把候选框锚到自绘光标；
        // 组合更新读取候选/结果；结束清空候选
        WM_IME_STARTCOMPOSITION => {
            overlay.sync_ime_window_pos();
            LRESULT(0)
        }
        WM_IME_COMPOSITION => {
            if overlay.is_editing_text() {
                overlay.on_text_composition(lparam.0 as u32);
            }
            LRESULT(0)
        }
        WM_IME_ENDCOMPOSITION => {
            if overlay.is_editing_text() {
                overlay.on_text_composition_end();
            }
            LRESULT(0)
        }
        WM_KEYUP => {
            let vk = wparam.0 as u32;
            // 空格松开：光标回到按当前位置判定的形状
            if vk == 0x20 {
                overlay.apply_cursor_now(hwnd);
            } else if vk == 0x12 {
                overlay.set_alt_peek_magnifier(false);
            } else if vk == VK_SNAPSHOT.0 as u32 {
                // PrintScreen 系统只派发松键消息、没有 WM_KEYDOWN（#67）
                keydown::run_quick_select(overlay, |o| o.on_aux_key(vk));
            }
            LRESULT(0)
        }
        WM_SYSKEYUP => {
            if wparam.0 as u32 == 0x12 {
                overlay.set_alt_peek_magnifier(false);
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        // 鼠标中键 / 侧键当热键：长截图键 / 贴选区 / 工具切换键绑到它们时直接生效；
        // 中键未被绑定为自定义键且已有选区时，直接贴图（PixPin 默认习惯）
        WM_MBUTTONDOWN | WM_XBUTTONDOWN => {
            overlay.clear_cancel_arm();
            if !overlay.is_editing_text()
                && let Some(vk) = crate::app::mouse::message_vk(msg, wparam.0)
            {
                let bound_as_aux = vk == overlay.pin_key
                    || vk == overlay.longshot_key
                    || vk == overlay.fullscreen_key
                    || vk == overlay.last_area_key
                    || overlay.mode_by_key(vk).is_some();
                if bound_as_aux {
                    keydown::run_quick_select(overlay, |o| o.on_aux_key(vk));
                } else if msg == WM_MBUTTONDOWN && overlay.selection.is_some() && overlay.can_export_outputs() {
                    overlay.on_pin();
                }
            }
            LRESULT(1) // XBUTTON 已处理
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn app_from(hwnd: HWND) -> Option<&'static mut Overlay> {
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
        if ptr == 0 {
            None
        } else {
            Some(&mut *(ptr as *mut Overlay))
        }
    }
}

#[cfg(test)]
mod tests {
    /// 覆盖层的 `WM_TIMER` 全靠 wparam 区分用途：**ID 撞车会让一个用途的定时器被另一个
    /// 用途的处理器吞掉**（把快速保存提示的 ID 设成 5，与候选框过渡动画的 5 相同，
    /// 结果一到吸附动画就把覆盖层当成「提示到点」关掉 —— 表现为按 F1 截面一闪就没）。
    /// 新增任何定时器都要进这张表。
    #[test]
    fn timer_ids_are_unique() {
        let ids = [
            ("tip", crate::overlay::toolbar::tip::TIMER_ID),
            ("cancel_hint", crate::overlay::cancel_hint::TIMER_ID),
            ("fade", crate::overlay::fade::TIMER_ID),
            ("snap_anim", crate::overlay::snap::ANIM_TIMER_ID),
            ("notice_toast", crate::overlay::toast::NOTICE_TIMER_ID),
            ("magnifier", crate::overlay::magnifier::TIMER_ID),
            ("agent_pick", super::super::agent_pick::TIMER_ID),
            ("edit_scroll_fade", crate::overlay::edit_scroll::FADE_TIMER_ID),
            ("edit_scroll_edge", crate::overlay::edit_scroll::EDGE_SCROLL_TIMER_ID),
        ];
        for (i, (name_a, va)) in ids.iter().enumerate() {
            for (name_b, vb) in &ids[i + 1..] {
                assert_ne!(va, vb, "{name_a} 与 {name_b} 的 WM_TIMER ID 撞车（都是 {va}）");
            }
        }
    }
}
