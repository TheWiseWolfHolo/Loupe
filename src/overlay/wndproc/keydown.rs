// SPDX-License-Identifier: GPL-3.0-only
//! 覆盖层键盘分发（`WM_KEYDOWN` / `WM_SYSKEYDOWN`）：从 `wndproc` 拆出（把那边撑过 300 行）。
//!
//! 两条消息的判定顺序是同一套：**保存组合键 → 空格 → 动作键 → 方向键 / 工具切换 / W·A·S·D 光标微调**。
//! `Alt+键` 走 `WM_SYSKEYDOWN`（普通键才走 `WM_KEYDOWN`），
//! 因此保存 / 快速保存（`Ctrl+S` / `Ctrl+Shift+S` / 自定义 Alt 组合）与 `Alt+C` 坐标复制都需在系统键路径处理。

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::UI::Input::Ime::ImmGetVirtualKey;
use windows::Win32::UI::WindowsAndMessaging::{DefWindowProcW, GetCursorPos, SetCursorPos};

use super::super::Overlay;
use super::super::cancel_hint;
use super::super::geometry::SelRect;
use super::savekeys;
use super::{ctrl_down, shift_down};
use crate::editor::{Mode, Tool};

/// 方向键缩边后的最小选区边长（像素）。
const MIN_SEL_EDGE: i32 = 2;

/// 用户绑定由 savekeys 先处理，保留两个固定别名。
fn pin_alias(vk: u32, ctrl: bool, shift: bool) -> bool {
    ctrl && !shift && matches!(vk, 0x54 | 0x32)
}

/// PixPin 官方 `Shift+1..0` 标注工具快捷键别名（仅 `Shift` 且未按 `Ctrl` 时生效）。
fn shift_tool_alias(vk: u32) -> Option<Tool> {
    match vk {
        0x31 => Some(Tool::Rect),
        0x32 => Some(Tool::Line),
        0x33 => Some(Tool::Arrow),
        0x34 => Some(Tool::Number),
        0x35 => Some(Tool::Freehand),
        0x36 => Some(Tool::Highlight),
        0x37 => Some(Tool::Blur),
        0x38 => Some(Tool::Text),
        0x30 => Some(Tool::Glow),
        _ => None,
    }
}

/// `W` / `A` / `S` / `D` 1px 光标微调步进（PixPin 像素级对齐）。
fn wasd_step(vk: u32) -> Option<(i32, i32)> {
    match vk {
        0x57 => Some((0, -1)), // W
        0x41 => Some((-1, 0)), // A
        0x53 => Some((0, 1)),  // S
        0x44 => Some((1, 0)),  // D
        _ => None,
    }
}

/// 方向键单边调整选区（PixPin：`Ctrl+方向键` 外扩 1px，`Shift+方向键` 内缩 1px）。
fn resize_selection_edge(mut r: SelRect, vk: u32, expand: bool, vw: i32, vh: i32) -> SelRect {
    match (expand, vk) {
        (true, 0x26) if r.y > 0 => {
            r.y -= 1;
            r.h += 1;
        }
        (true, 0x28) if r.y + r.h < vh => r.h += 1,
        (true, 0x25) if r.x > 0 => {
            r.x -= 1;
            r.w += 1;
        }
        (true, 0x27) if r.x + r.w < vw => r.w += 1,
        (false, 0x26) if r.h > MIN_SEL_EDGE => {
            r.y += 1;
            r.h -= 1;
        }
        (false, 0x28) if r.h > MIN_SEL_EDGE => r.h -= 1,
        (false, 0x25) if r.w > MIN_SEL_EDGE => {
            r.x += 1;
            r.w -= 1;
        }
        (false, 0x27) if r.w > MIN_SEL_EDGE => r.w -= 1,
        _ => {}
    }
    r
}

/// 按当前光标位置平移 1px（系统会随之投递 `WM_MOUSEMOVE`，放大镜与吸附自动跟随）。
fn nudge_cursor(dx: i32, dy: i32) {
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_ok() {
            let _ = SetCursorPos(pt.x + dx, pt.y + dy);
        }
    }
}

/// 取回真实虚拟键码：中文 IME 活动时系统会上报 `VK_PROCESSKEY(0xE5)`，经 `ImmGetVirtualKey` 还原。
fn resolve_vk(hwnd: HWND, wparam: WPARAM) -> u32 {
    if wparam.0 as u32 == 0xE5 {
        unsafe { ImmGetVirtualKey(hwnd) }
    } else {
        wparam.0 as u32
    }
}

/// 执行快速选区动作（`F` / `Ctrl+A` / `R` / `Shift+R` / 辅助键）：
/// 若选区发生变化且残留有不规则/多窗口掩码，则清除旧掩码并重绘新选区，避免全屏或历史选区被旧掩码裁切。
pub(super) fn run_quick_select(overlay: &mut Overlay, action: impl FnOnce(&mut Overlay)) {
    let before = overlay.selection;
    action(overlay);
    if super::super::irregular::clear_mask_on_selection_change(
        before,
        overlay.selection,
        &mut overlay.irregular_mask,
        &mut overlay.drag_orig_mask,
    ) && let Some(sel) = overlay.selection
    {
        let pad = overlay.dirty_pad();
        overlay.repaint(super::super::geometry::expand_rect(sel, pad));
    }
}

/// 方向键分发：选中标注对象时保持对象微调（1px / Shift 5px）；
/// 无选中对象且有选区时：裸方向键平移 1px、`Shift+方向键` 内缩对应边 1px、`Ctrl+方向键` 外扩对应边 1px。
fn handle_arrow(overlay: &mut Overlay, vk: u32, ctrl: bool, shift: bool) {
    if overlay.obj_drag.is_some()
        || overlay.ctrl_drag.is_some()
        || overlay.drag.is_some()
        || overlay.draft.is_some()
        || overlay.pending_click.is_some()
    {
        return;
    }
    if overlay.selected.is_some() {
        if !ctrl && let Some((dx, dy)) = crate::app::hotkey::arrow_step(vk, shift) {
            overlay.nudge(dx, dy);
        }
        return;
    }
    if overlay.locked_selection {
        if !ctrl && overlay.on_edit_scroll_key(vk, shift) {
            return;
        }
        return;
    }
    let Some(sel) = overlay.selection else {
        // 还没框选：方向键逐像素移动光标，对准取色点或选区起点
        if !ctrl && let Some((dx, dy)) = crate::app::hotkey::arrow_step(vk, shift) {
            nudge_cursor(dx, dy);
        }
        return;
    };
    let (vw, vh) = (overlay.display.width() as i32, overlay.display.height() as i32);
    if (ctrl && !shift) || (shift && !ctrl) {
        let next = resize_selection_edge(sel, vk, ctrl, vw, vh);
        if next != sel {
            if let Some(mask) = overlay.irregular_mask.as_mut() {
                mask.remap(sel, next);
            }
            overlay.set_selection(Some(next));
        }
    } else if !ctrl
        && !shift
        && let Some((dx, dy)) = crate::app::hotkey::arrow_step(vk, false)
    {
        overlay.nudge(dx, dy);
    }
}

/// `WM_KEYDOWN`：覆盖层内的大部分按键。
pub(super) fn on_keydown(overlay: &mut Overlay, hwnd: HWND, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if wparam.0 == 0x1B && overlay.agent_pick.is_some() {
        overlay.cancel_agent_pick(crate::agent::ErrorCode::Cancelled, "用户取消了框选");
        return LRESULT(0);
    }
    // 文本输入中：只处理输入相关按键，拦截全局快捷键与空格抓手切换
    if overlay.is_editing_text() {
        overlay.on_text_key(wparam.0 as u32, shift_down(), ctrl_down());
        return LRESULT(0);
    }
    let repeat = (lparam.0 as u32 >> 30) & 1 != 0;
    let vk = resolve_vk(hwnd, wparam);
    if overlay.handle_size_input(vk) {
        return LRESULT(0);
    }
    let (ctrl, shift) = (ctrl_down(), shift_down());
    let (plain, outputs, export_outputs) = (!ctrl && !shift, !overlay.locked_selection, overlay.can_export_outputs());
    // 除 Esc / Ctrl+W 外的按键都解除取消待命
    if vk != 0x1B && !(ctrl && !shift && vk == 0x57) {
        overlay.clear_cancel_arm();
    }
    // 保存 / 快速保存：带修饰键的组合键先于无修饰键判定；提示可见期间只接受收尾
    if savekeys::handle(overlay, vk, false) {
        return LRESULT(0);
    }
    // 空格按下立即刷新光标；贴图编辑模式下空格 = 完成
    if vk == 0x20 {
        if overlay.locked_selection {
            overlay.finish_output();
        } else {
            overlay.apply_cursor_now(hwnd);
        }
        return LRESULT(0);
    }
    match vk {
        // Esc / Ctrl+W：折线绘制中先取消当前折线；不规则采集/选区阶段回退，否则分层取消
        0x1B if overlay.polyline_drawing => overlay.cancel_polyline(),
        0x1B => {
            if !overlay.try_cancel_irregular(cancel_hint::KEY_ESCAPE) {
                overlay.on_cancel(cancel_hint::KEY_ESCAPE);
            }
        }
        0x57 if ctrl && !shift => overlay.on_cancel(cancel_hint::KEY_ESCAPE),
        // Enter：折线绘制中完成当前折线；多边形/多窗口采集态闭合确认；否则完成截图输出
        0x0D if overlay.polyline_drawing => overlay.finish_polyline(),
        0x0D if overlay.selection.is_none() && !overlay.poly_pts.is_empty() => overlay.commit_polygon(),
        0x0D if overlay.selection.is_none() && !overlay.multi_windows.is_empty() => overlay.commit_multi_windows(),
        0x0D if ctrl && outputs => {
            if !repeat {
                overlay.collect_selection(shift);
            }
        }
        0x0D => overlay.finish_output(),
        0x47 if ctrl && !shift && outputs => overlay.start_size_input(),
        0x50 if ctrl && shift && outputs => overlay.enable_private(),
        0x08 if plain && overlay.selection.is_none() && !overlay.series.pieces.is_empty() => overlay.undo_piece(),
        // Ctrl+Shift+Delete：一键清空全部标注（单步可撤销）
        0x2E if ctrl && shift => overlay.clear_all_annotations(),
        // Ctrl+Shift+C：复制 Markdown Base64 图片
        0x43 if ctrl && shift && overlay.agent_pick.is_none() && overlay.selection.is_some() => {
            overlay.on_copy_markdown_image()
        }
        // Ctrl+A：全屏选区（PixPin 两段式：第 1 次当前显示器，第 2 次全部虚拟屏）
        0x41 if ctrl && !shift && outputs => run_quick_select(overlay, Overlay::on_select_all),
        // Shift+C：PixPin 官方 OCR 快捷键（保留无修饰 O 作别名）
        0x43 if !ctrl && shift && outputs && overlay.selection.is_some() => overlay.on_ocr(),
        // Shift+Q：后台离线识别表格并复制 TSV（Excel / WPS）
        0x51 if !ctrl && shift && outputs && overlay.agent_pick.is_none() && overlay.selection.is_some() => {
            overlay.on_quick_export_table()
        }
        // Q：无选区普通截图阶段循环切换选区模式（矩形 / 套索 / 多边形 / 多窗口）
        0x51 if plain && overlay.mode_pill_eligible() && overlay.mode_by_key(0x51).is_none() => {
            overlay.cycle_capture_mode()
        }
        // Shift+E：后台离线识别文档结构并复制 Markdown
        0x45 if !ctrl && shift && outputs && overlay.agent_pick.is_none() && overlay.selection.is_some() => {
            overlay.on_quick_export_markdown()
        }
        // Shift+W：一键放置 / 切换置顶水印（平铺 / 右下角 / 关闭）
        0x57 if !ctrl && shift && overlay.selection.is_some() => overlay.toggle_watermark(),
        // Shift+B：循环切换序号徽标 5 种外观样式
        0x42 if !ctrl && shift && overlay.selection.is_some() => overlay.cycle_badge_style(),
        // Shift+R：向前循环最近 20 条历史选区
        0x52 if ctrl && !shift && outputs && !repeat => overlay.repeat_output(),
        0x52 if !ctrl && shift && outputs => run_quick_select(overlay, |o| o.cycle_region_history(false)),
        // 像素放大镜取色：无修饰 C 先试复制色值，再试绘制态直接吸色到当前色块
        0x43 if plain && overlay.on_magnifier_copy() => {}
        0x43 if plain && overlay.mode_by_key(0x43).is_none() && overlay.on_eyedropper_pick() => {}
        0x10 if !repeat && !ctrl && overlay.on_magnifier_toggle_fmt() => {}
        0x43 if ctrl && !shift => overlay.on_copy(),
        // PageUp / PageDown / Home / End：超长图 1:1 可滚动标注模式快捷翻页与直达首尾
        0x21..=0x24 if !ctrl && overlay.is_edit_scrollable() && overlay.on_edit_scroll_key(vk, shift) => {}
        // 贴选区（支持 PixPin Ctrl+T / Ctrl+2 以及用户配置的 pin_key；不抢占裸数字工具键 2）
        k if export_outputs && !super::win_down() && pin_alias(k, ctrl, shift) => overlay.on_pin(),
        // 长截图键（默认 L）与快速选区键（默认 F / R）
        k if plain && outputs && k != crate::settings::UNBOUND && k == overlay.longshot_key => overlay.on_longshot(),
        k if plain && outputs && k != crate::settings::UNBOUND && k == overlay.fullscreen_key => {
            run_quick_select(overlay, Overlay::on_select_fullscreen)
        }
        k if plain && outputs && k != crate::settings::UNBOUND && k == overlay.last_area_key => {
            run_quick_select(overlay, Overlay::on_select_last_area)
        }
        0x5A if ctrl && !shift && overlay.selection.is_none() && !overlay.series.pieces.is_empty() => {
            overlay.undo_piece()
        }
        0x5A if ctrl => {
            if shift {
                overlay.on_redo()
            } else {
                overlay.on_undo()
            }
        }
        0x59 if ctrl && !shift => overlay.on_redo(),
        // Tab：折线中切换末端箭头 / 无选区切换控件吸附 / 矩形↔椭圆互切 / 直线形态循环
        0x09 if plain && !repeat => {
            if overlay.reverse_leader() {
                return LRESULT(0);
            }
            if overlay.toggle_polyline_arrow() {
                // 已切换折线箭头
            } else if overlay.selection.is_none() {
                let _ = overlay.toggle_control_snap();
            } else if overlay.mode == Mode::Draw(Tool::Rect) {
                overlay.switch_mode(Mode::Draw(Tool::Ellipse));
            } else if overlay.mode == Mode::Draw(Tool::Ellipse) {
                overlay.switch_mode(Mode::Draw(Tool::Rect));
            } else if overlay.mode == Mode::Draw(Tool::Line) {
                let next = overlay.line_shape.next();
                overlay.apply_action(super::super::toolbar::Action::LineShape(next));
                overlay.show_notice_toast(&format!("线条形态：{}", next.label()));
            }
        }
        // B：导出美化开关（圆角 0..=100 + 柔和阴影 + 暖底留白，跨会话持久化）
        0x42 if plain && overlay.selection.is_some() && overlay.mode_by_key(0x42).is_none() => {
            overlay.toggle_beautify();
        }
        // [ / ]：美化开启时按 4px 步进调节圆角半径（0..=100）
        0xDB if plain && overlay.selection.is_some() && overlay.beautify.enabled => {
            overlay.beautify.radius = overlay.beautify.radius.saturating_sub(4);
            overlay.repaint_info_pill();
            let r = overlay.beautify.radius;
            overlay.show_notice_toast(&format!("美化圆角 R{r}"));
        }
        0xDD if plain && overlay.selection.is_some() && overlay.beautify.enabled => {
            overlay.beautify.radius = (overlay.beautify.radius + 4).min(100);
            overlay.repaint_info_pill();
            let r = overlay.beautify.radius;
            overlay.show_notice_toast(&format!("美化圆角 R{r}"));
        }
        // G：三分法构图辅助线开关（仅屏幕显示，不烘焙）
        0x47 if plain && overlay.selection.is_some() && overlay.mode_by_key(0x47).is_none() => {
            overlay.show_grid = !overlay.show_grid;
            if let Some(sel) = overlay.selection {
                overlay.repaint(sel);
            }
            overlay.show_notice_toast(if overlay.show_grid {
                "三分法网格已开启"
            } else {
                "三分法网格已关闭"
            });
        }
        // P：切换相对选区坐标 / 全局屏幕坐标
        0x50 if plain && overlay.mode_by_key(0x50).is_none() => {
            overlay.relative_coords = !overlay.relative_coords;
            overlay.sync_magnifier_rel_origin();
            overlay.repaint_info_pill();
            overlay.show_notice_toast(if overlay.relative_coords {
                "坐标模式：相对选区左上角"
            } else {
                "坐标模式：全局屏幕坐标"
            });
        }
        // 反引号键（`）：切换捕获鼠标指针显示与导出烘焙
        0xC0 if plain && outputs => {
            overlay.show_cursor = !overlay.show_cursor;
            if let Some(sel) = overlay.selection {
                overlay.repaint(sel);
            }
            let msg = if !overlay.show_cursor {
                "鼠标指针已隐藏"
            } else if overlay.captured_cursor.is_some() {
                "已显示捕获的鼠标指针"
            } else {
                "未捕获到可见鼠标指针"
            };
            overlay.show_notice_toast(msg);
        }
        // , / .：回溯与前进历史截图内容（20 条本地 LRU）
        0xBC if plain && outputs => overlay.step_shot_history(true),
        0xBE if plain && outputs => overlay.step_shot_history(false),
        // Z / X：增减当前选中序号或下一新建序号
        0x5A if plain
            && overlay.selection.is_some()
            && overlay.mode_by_key(0x5A).is_none()
            && overlay.adjust_serial_number(1) => {}
        0x58 if plain
            && overlay.selection.is_some()
            && overlay.mode_by_key(0x58).is_none()
            && overlay.adjust_serial_number(-1) => {}
        // F5：刷新底图（PixPin 习惯，保留已有选区与标注）
        0x74 if plain && outputs && overlay.mode_by_key(0x74).is_none() => overlay.on_refresh_screen(),
        // M：模糊工具或选中模糊对象时循环切换马赛克 / 高斯 / 纯色 / 智能擦除
        0x4D if plain && overlay.mode_by_key(0x4D).is_none() && overlay.toggle_blur_mosaic() => {}
        // E：橡皮擦模式开关（点击或拖动擦除标注）
        0x45 if plain && overlay.selection.is_some() && overlay.mode_by_key(0x45).is_none() => {
            overlay.switch_mode(Mode::Erase)
        }
        // O：离线 OCR 别名
        0x4F if plain && outputs && overlay.selection.is_some() && overlay.mode_by_key(0x4F).is_none() => {
            overlay.on_ocr()
        }
        // Backspace：多边形点选或多窗口预选阶段撤销最后一个顶点 / 窗口
        0x08 if plain
            && overlay.selection.is_none()
            && (overlay.pop_polygon_vertex() || overlay.pop_multi_window()) => {}
        // 删除选中对象
        0x2E | 0x08 if plain && overlay.on_delete_selected() => {}
        _ => {
            if matches!(vk, 0x25..=0x28) {
                handle_arrow(overlay, vk, ctrl, shift);
                return LRESULT(0);
            }
            if shift
                && !ctrl
                && let Some(tool) = shift_tool_alias(vk)
            {
                overlay.switch_mode(Mode::Draw(tool));
                return LRESULT(0);
            }
            if plain {
                if let Some(m) = overlay.mode_by_key(vk) {
                    overlay.switch_mode(m);
                    return LRESULT(0);
                }
                if let Some((dx, dy)) = wasd_step(vk)
                    && vk != overlay.longshot_key
                    && vk != overlay.fullscreen_key
                    && vk != overlay.last_area_key
                {
                    nudge_cursor(dx, dy);
                }
            }
        }
    }
    LRESULT(0)
}

/// `WM_SYSKEYDOWN`：`F10` 是系统菜单键、`Alt+键` 也走这里。
/// 只接管保存组合、`Alt+C` 坐标复制与动作键，其余透传保留 `Alt+F4` / `Alt+Tab` 等系统组合。
pub(super) fn on_syskeydown(overlay: &mut Overlay, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let vk = resolve_vk(hwnd, wparam);
    let repeat = (lparam.0 as u32 >> 30) & 1 != 0;
    let alt_down = (lparam.0 as u32 >> 29) & 1 != 0;
    // 选区确认后按住 Alt 临时显示放大镜与十字参考线
    if vk == 0x12 && !repeat && !overlay.is_editing_text() {
        overlay.set_alt_peek_magnifier(true);
        return LRESULT(0);
    }
    if !overlay.is_editing_text() && savekeys::handle(overlay, vk, alt_down) {
        return LRESULT(0);
    }
    // Alt+W：进入水印文字内联编辑
    if alt_down
        && !ctrl_down()
        && !shift_down()
        && !overlay.is_editing_text()
        && vk == 0x57
        && overlay.selection.is_some()
    {
        overlay.begin_edit_watermark();
        return LRESULT(0);
    }
    // Alt+C：放大镜可见时复制当前光标屏幕坐标（`"x, y"`，PixPin 习惯）
    if alt_down
        && !ctrl_down()
        && !shift_down()
        && !overlay.is_editing_text()
        && vk == 0x43
        && overlay.on_magnifier_copy_coords()
    {
        return LRESULT(0);
    }
    let pin_sys_ok = overlay.pin_key != crate::settings::UNBOUND
        && vk == overlay.pin_key
        && (overlay.pin_key >= 0x70 || overlay.pin_key <= 0x06);
    let action = !overlay.locked_selection
        && (pin_sys_ok
            || (vk != crate::settings::UNBOUND && vk == overlay.longshot_key)
            || (vk != crate::settings::UNBOUND && vk == overlay.fullscreen_key)
            || (vk != crate::settings::UNBOUND && vk == overlay.last_area_key));
    if alt_down || overlay.is_editing_text() || !action {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    run_quick_select(overlay, |o| o.on_aux_key(vk));
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn pin_key_matches(key: u32, vk: u32, ctrl: bool, shift: bool) -> bool {
        let mods = if key == 0x32 {
            crate::settings::hotkey::MOD_CTRL_BIT
        } else {
            0
        };
        pin_alias(vk, ctrl, shift) || crate::overlay::quicksave::combo_match(key, mods, vk, ctrl, shift, false, false)
    }

    /// 贴图键匹配：默认 `pin_key = 2` 时裸按 `2` 绝不能抢走椭圆工具；`Ctrl+T` / `Ctrl+2` 均可贴图；
    /// 用户改回 `F3` 时单按 `F3` 仍可贴图。
    #[test]
    fn pin_key_does_not_hijack_plain_digit_tool_key() {
        // 默认配置：pin_key = 0x32 ('2')
        assert!(!pin_key_matches(0x32, 0x32, false, false), "裸按 2 应留给椭圆工具");
        assert!(!pin_key_matches(0x32, 0x32, false, true), "Shift+2 应留给直线别名");
        assert!(pin_key_matches(0x32, 0x32, true, false), "Ctrl+2 应触发贴图");
        assert!(pin_key_matches(0x32, 0x54, true, false), "Ctrl+T 应触发贴图");
        assert!(!pin_key_matches(0x32, 0x54, false, false), "裸按 T 不触发贴图");
        // 用户配置为 F3（0x72）
        assert!(pin_key_matches(0x72, 0x72, false, false), "F3 应单键触发贴图");
        assert!(!pin_key_matches(0x72, 0x72, true, false), "Ctrl+F3 不匹配裸 F3");
        assert!(pin_key_matches(0x72, 0x54, true, false), "Ctrl+T 始终可用");
    }

    /// PixPin 官方 `Shift+1..0` 工具快捷键别名表。
    #[test]
    fn shift_digit_aliases_match_pixpin_tools() {
        assert_eq!(shift_tool_alias(0x31), Some(Tool::Rect));
        assert_eq!(shift_tool_alias(0x32), Some(Tool::Line));
        assert_eq!(shift_tool_alias(0x33), Some(Tool::Arrow));
        assert_eq!(shift_tool_alias(0x34), Some(Tool::Number));
        assert_eq!(shift_tool_alias(0x35), Some(Tool::Freehand));
        assert_eq!(shift_tool_alias(0x36), Some(Tool::Highlight));
        assert_eq!(shift_tool_alias(0x37), Some(Tool::Blur));
        assert_eq!(shift_tool_alias(0x38), Some(Tool::Text));
        assert_eq!(shift_tool_alias(0x30), Some(Tool::Glow));
        assert_eq!(shift_tool_alias(0x39), None);
    }

    /// `Shift+方向键` 内缩对应边 1px（下限 2px），`Ctrl+方向键` 外扩对应边 1px（限制在屏内）。
    #[test]
    fn arrow_edge_resize_shrinks_and_expands_with_clamping() {
        let s = SelRect {
            x: 10,
            y: 20,
            w: 100,
            h: 50,
        };
        // Shift 内缩
        assert_eq!(
            resize_selection_edge(s, 0x26, false, 1920, 1080),
            SelRect {
                x: 10,
                y: 21,
                w: 100,
                h: 49
            }
        );
        assert_eq!(
            resize_selection_edge(s, 0x28, false, 1920, 1080),
            SelRect {
                x: 10,
                y: 20,
                w: 100,
                h: 49
            }
        );
        assert_eq!(
            resize_selection_edge(s, 0x25, false, 1920, 1080),
            SelRect {
                x: 11,
                y: 20,
                w: 99,
                h: 50
            }
        );
        assert_eq!(
            resize_selection_edge(s, 0x27, false, 1920, 1080),
            SelRect {
                x: 10,
                y: 20,
                w: 99,
                h: 50
            }
        );
        // Ctrl 外扩
        assert_eq!(
            resize_selection_edge(s, 0x26, true, 1920, 1080),
            SelRect {
                x: 10,
                y: 19,
                w: 100,
                h: 51
            }
        );
        assert_eq!(
            resize_selection_edge(s, 0x28, true, 1920, 1080),
            SelRect {
                x: 10,
                y: 20,
                w: 100,
                h: 51
            }
        );
        assert_eq!(
            resize_selection_edge(s, 0x25, true, 1920, 1080),
            SelRect {
                x: 9,
                y: 20,
                w: 101,
                h: 50
            }
        );
        assert_eq!(
            resize_selection_edge(s, 0x27, true, 1920, 1080),
            SelRect {
                x: 10,
                y: 20,
                w: 101,
                h: 50
            }
        );
        // 最小边长 2px 钳制
        let tiny = SelRect {
            x: 10,
            y: 20,
            w: 2,
            h: 2,
        };
        for vk in [0x25, 0x26, 0x27, 0x28] {
            assert_eq!(resize_selection_edge(tiny, vk, false, 1920, 1080), tiny);
        }
        // 屏幕边界钳制
        let full = SelRect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1080,
        };
        for vk in [0x25, 0x26, 0x27, 0x28] {
            assert_eq!(resize_selection_edge(full, vk, true, 1920, 1080), full);
        }
    }

    #[test]
    fn wasd_steps_cover_four_directions() {
        assert_eq!(wasd_step(0x57), Some((0, -1)));
        assert_eq!(wasd_step(0x41), Some((-1, 0)));
        assert_eq!(wasd_step(0x53), Some((0, 1)));
        assert_eq!(wasd_step(0x44), Some((1, 0)));
        assert_eq!(wasd_step(0x4C), None);
    }
}
