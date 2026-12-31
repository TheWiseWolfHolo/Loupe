// SPDX-License-Identifier: GPL-3.0-only
//! 长截图执行窗口的消息处理：按钮/键位分发、交互式选区调整、预览裁剪联动、精细微滚、完成与另存为。
//! 从 `window` 拆出，窗口创建与 `Win` 定义仍在 `window`。

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey, ReleaseCapture, SetCapture,
    TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, UnregisterHotKey,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::FinishMode;
use super::autoscroll::PauseReason;
use super::bar::Button;
use super::border::{self, WM_APP_REGION_COMMIT, WM_APP_REGION_LIVE};
use super::present::{ctrl_down, redraw, shift_down, win_from};
use super::preview::{CropEdge, WM_APP_CROP_DELTA, WM_APP_CROP_SET, WM_APP_PREVIEW_REDRAW};
use super::tip::{DELAY_MS as TIP_DELAY_MS, TIMER_ID as TIP_TIMER};
use super::window::{
    HK_ENTER, HK_ESC, HK_PIN, HK_SAVE, HK_UNDO, MICRO_WHEEL_DELTA, RegionBtnPress, TIMER_ID, Win, virtual_screen,
};

/// PixPin 兼容及裁剪/动作/选区/微滚扩展热键 ID（与 `window.rs` 的 301..=305 错开）。
const HK_PIN_CTRL_T: i32 = 306;
const HK_PIN_CTRL_2: i32 = 307;
const HK_CANCEL_CTRL_W: i32 = 308;
const HK_QUICK_SAVE: i32 = 309;
const HK_AUTO_CROP: i32 = 310;
const HK_CROP_BOTTOM: i32 = 311;
const HK_CROP_BOTTOM_UNDO: i32 = 312;
const HK_CROP_TOP: i32 = 313;
const HK_CROP_TOP_UNDO: i32 = 314;
const HK_CROP_RESET: i32 = 315;
const HK_EDIT: i32 = 316;
const HK_OCR: i32 = 317;
const HK_AUTO_SCROLL: i32 = 318;
const HK_HORIZONTAL: i32 = 319;
const HK_ADJUST_REGION: i32 = 320;
const HK_MICRO_DOWN: i32 = 321;
const HK_MICRO_UP: i32 = 322;
const HK_MICRO_RIGHT: i32 = 323;
const HK_MICRO_LEFT: i32 = 324;
/// 仅在完整选区编辑态下临时注册的方向键热键 ID（退出编辑态立即注销）。
const HK_EDIT_LEFT: i32 = 325;
const HK_EDIT_RIGHT: i32 = 326;
const HK_EDIT_UP: i32 = 327;
const HK_EDIT_DOWN: i32 = 328;
const HK_EDIT_SHIFT_LEFT: i32 = 329;
const HK_EDIT_SHIFT_RIGHT: i32 = 330;
const HK_EDIT_SHIFT_UP: i32 = 331;
const HK_EDIT_SHIFT_DOWN: i32 = 332;

/// 「调整选区」按钮按住拖动的防抖阈值（像素）：超过即进入实时平移模式。
const QUICK_PAN_THRESHOLD_PX: i32 = 3;

/// 「更多选项」弹出菜单动作 ID。
const MENU_AUTO_CROP: usize = 1;
const MENU_HORIZONTAL: usize = 2;
const MENU_CROP_TOP: usize = 3;
const MENU_CROP_BOTTOM: usize = 4;
const MENU_CROP_RESET: usize = 5;
const MENU_ADJUST_REGION: usize = 6;

/// 构建「更多选项」自绘弹出菜单项（纯函数，便于单测校验文案、快捷键与勾选态）。
fn build_more_menu_items(
    auto_crop: bool,
    horizontal: bool,
    crop_top: u32,
    crop_bottom: u32,
    adjusting: bool,
) -> Vec<crate::app::popmenu::Item> {
    use crate::app::popmenu::{Item, MenuIcon};

    let mut items = Vec::with_capacity(6);
    items.push(
        Item::new(MENU_AUTO_CROP, "自动裁剪（回滚去重）")
            .with_icon(MenuIcon::Crop)
            .with_shortcut("A")
            .with_checked(auto_crop),
    );
    items.push(
        Item::new(MENU_HORIZONTAL, "横向长截图（左右滚动）")
            .with_icon(MenuIcon::AlignH)
            .with_shortcut("H")
            .with_checked(horizontal),
    );
    let top_label = if horizontal {
        "裁去左侧 24px"
    } else {
        "裁去顶部 24px"
    };
    let bottom_label = if horizontal {
        "裁去右侧 24px"
    } else {
        "裁去底部 24px"
    };
    items.push(
        Item::new(MENU_CROP_TOP, top_label)
            .with_icon(MenuIcon::Crop)
            .with_shortcut("K")
            .with_sep(),
    );
    items.push(
        Item::new(MENU_CROP_BOTTOM, bottom_label)
            .with_icon(MenuIcon::Crop)
            .with_shortcut("J"),
    );
    if crop_top > 0 || crop_bottom > 0 {
        items.push(
            Item::new(MENU_CROP_RESET, "重置裁剪")
                .with_icon(MenuIcon::Reset)
                .with_shortcut("R"),
        );
    }
    items.push(
        Item::new(MENU_ADJUST_REGION, "调整选区")
            .with_icon(MenuIcon::CustomArea)
            .with_shortcut("M")
            .with_checked(adjusting)
            .with_sep(),
    );
    items
}

/// 分发除「更多选项」「调整选区」「另存为」外的状态条按钮单击动作。
fn dispatch_bar_click(win: &mut Win, hit: Option<Button>) {
    match hit {
        Some(Button::AutoScroll) => win.toggle_auto_scroll(),
        Some(Button::Undo) => win.session.undo(),
        Some(Button::Edit) => finish_with(win, FinishMode::Edit),
        Some(Button::Ocr) => finish_with(win, FinishMode::Ocr),
        Some(Button::Pin) => finish_pin(win),
        Some(Button::Done) => finish(win),
        Some(Button::Cancel) => {
            win.session.cancelled = true;
            win.done = true;
        }
        Some(Button::AdjustRegion | Button::More | Button::SaveAs) | None => {}
    }
}

/// 展开「更多选项」自绘弹出菜单：脱离 `&mut Win` 借用后再运行模态消息循环，
/// 展开期间暂停定时抓帧、自动滚动与全局热键，避免弹窗被覆盖或 Esc/Enter 误触退出。
fn open_more_menu(hwnd: HWND) {
    let (items, palette) = {
        let Some(win) = win_from(hwnd) else {
            return;
        };
        if win.menu_open {
            return;
        }
        if win.auto_scroll.is_running() {
            win.pause_auto_scroll(PauseReason::Manual);
        }
        win.hide_tip();
        win.menu_open = true;
        win.dirty = true;
        let items = build_more_menu_items(
            win.session.auto_crop(),
            win.session.horizontal(),
            win.session.crop_top(),
            win.session.crop_bottom(),
            win.is_adjusting_region(),
        );
        (items, win.palette)
    };
    redraw(hwnd);

    unregister_longshot_hotkeys(hwnd);
    super::window::unregister_hotkeys(hwnd);
    let chosen = crate::app::popmenu::popup_at(hwnd, items, palette, crate::app::popmenu::Anchor::AboveLeft);
    super::window::register_hotkeys(hwnd);
    register_longshot_hotkeys(hwnd);

    let need_commit_edit = {
        let Some(win) = win_from(hwnd) else {
            return;
        };
        win.menu_open = false;
        win.more_btn_down = false;
        win.hover = None;
        if win.region_edit.is_some() {
            register_region_edit_hotkeys(hwnd);
        }
        chosen.is_some() && win.region_edit.is_some()
    };
    if need_commit_edit {
        Win::commit_region_edit_modal(hwnd);
    }

    if let Some(id) = chosen
        && let Some(win) = win_from(hwnd)
    {
        if id == MENU_ADJUST_REGION {
            if !need_commit_edit {
                win.enter_region_edit(hwnd);
            }
        } else {
            match id {
                MENU_AUTO_CROP => {
                    let enabled = win.session.toggle_auto_crop();
                    super::persist_auto_crop(enabled);
                }
                MENU_HORIZONTAL => win.toggle_horizontal(),
                MENU_CROP_TOP => {
                    win.session.trim_top();
                }
                MENU_CROP_BOTTOM => {
                    win.session.trim_bottom();
                }
                MENU_CROP_RESET => {
                    win.session.reset_crop();
                }
                _ => {}
            }
        }
        win.dirty = true;
    } else if let Some(win) = win_from(hwnd) {
        win.dirty = true;
    }
    redraw(hwnd);
}

pub(super) fn register_longshot_hotkeys(hwnd: HWND) {
    unsafe {
        let _ = RegisterHotKey(Some(hwnd), HK_PIN_CTRL_T, MOD_CONTROL | MOD_NOREPEAT, 0x54);
        let _ = RegisterHotKey(Some(hwnd), HK_PIN_CTRL_2, MOD_CONTROL | MOD_NOREPEAT, 0x32);
        let _ = RegisterHotKey(Some(hwnd), HK_CANCEL_CTRL_W, MOD_CONTROL | MOD_NOREPEAT, 0x57);
        let _ = RegisterHotKey(Some(hwnd), HK_QUICK_SAVE, MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT, 0x53);
        let _ = RegisterHotKey(Some(hwnd), HK_AUTO_CROP, MOD_NOREPEAT, 0x41);
        let _ = RegisterHotKey(Some(hwnd), HK_HORIZONTAL, MOD_NOREPEAT, 0x48);
        let _ = RegisterHotKey(Some(hwnd), HK_CROP_BOTTOM, HOT_KEY_MODIFIERS(0), 0x4A);
        let _ = RegisterHotKey(Some(hwnd), HK_CROP_BOTTOM_UNDO, MOD_SHIFT, 0x4A);
        let _ = RegisterHotKey(Some(hwnd), HK_CROP_TOP, HOT_KEY_MODIFIERS(0), 0x4B);
        let _ = RegisterHotKey(Some(hwnd), HK_CROP_TOP_UNDO, MOD_SHIFT, 0x4B);
        let _ = RegisterHotKey(Some(hwnd), HK_CROP_RESET, MOD_NOREPEAT, 0x52);
        let _ = RegisterHotKey(Some(hwnd), HK_EDIT, MOD_NOREPEAT, 0x45);
        let _ = RegisterHotKey(Some(hwnd), HK_OCR, MOD_SHIFT | MOD_NOREPEAT, 0x43);
        let _ = RegisterHotKey(Some(hwnd), HK_AUTO_SCROLL, MOD_NOREPEAT, 0x47);
        let _ = RegisterHotKey(Some(hwnd), HK_ADJUST_REGION, MOD_NOREPEAT, 0x4D);
        // 零钩子精细微滚（Alt+方向键，允许按住连发）
        let _ = RegisterHotKey(Some(hwnd), HK_MICRO_DOWN, MOD_ALT, 0x28);
        let _ = RegisterHotKey(Some(hwnd), HK_MICRO_UP, MOD_ALT, 0x26);
        let _ = RegisterHotKey(Some(hwnd), HK_MICRO_RIGHT, MOD_ALT, 0x27);
        let _ = RegisterHotKey(Some(hwnd), HK_MICRO_LEFT, MOD_ALT, 0x25);
    }
}

pub(super) fn unregister_longshot_hotkeys(hwnd: HWND) {
    unsafe {
        for id in [
            HK_PIN_CTRL_T,
            HK_PIN_CTRL_2,
            HK_CANCEL_CTRL_W,
            HK_QUICK_SAVE,
            HK_AUTO_CROP,
            HK_HORIZONTAL,
            HK_CROP_BOTTOM,
            HK_CROP_BOTTOM_UNDO,
            HK_CROP_TOP,
            HK_CROP_TOP_UNDO,
            HK_CROP_RESET,
            HK_EDIT,
            HK_OCR,
            HK_AUTO_SCROLL,
            HK_ADJUST_REGION,
            HK_MICRO_DOWN,
            HK_MICRO_UP,
            HK_MICRO_RIGHT,
            HK_MICRO_LEFT,
        ] {
            let _ = UnregisterHotKey(Some(hwnd), id);
        }
    }
    unregister_region_edit_hotkeys(hwnd);
}

/// 选区编辑态下临时注册方向键与 Shift+方向键热键（不抢目标窗口焦点也能微调选区）。
pub(super) fn register_region_edit_hotkeys(hwnd: HWND) {
    unsafe {
        let _ = RegisterHotKey(Some(hwnd), HK_EDIT_LEFT, HOT_KEY_MODIFIERS(0), 0x25);
        let _ = RegisterHotKey(Some(hwnd), HK_EDIT_UP, HOT_KEY_MODIFIERS(0), 0x26);
        let _ = RegisterHotKey(Some(hwnd), HK_EDIT_RIGHT, HOT_KEY_MODIFIERS(0), 0x27);
        let _ = RegisterHotKey(Some(hwnd), HK_EDIT_DOWN, HOT_KEY_MODIFIERS(0), 0x28);
        let _ = RegisterHotKey(Some(hwnd), HK_EDIT_SHIFT_LEFT, MOD_SHIFT, 0x25);
        let _ = RegisterHotKey(Some(hwnd), HK_EDIT_SHIFT_UP, MOD_SHIFT, 0x26);
        let _ = RegisterHotKey(Some(hwnd), HK_EDIT_SHIFT_RIGHT, MOD_SHIFT, 0x27);
        let _ = RegisterHotKey(Some(hwnd), HK_EDIT_SHIFT_DOWN, MOD_SHIFT, 0x28);
    }
}

/// 退出选区编辑态时注销方向键热键。
pub(super) fn unregister_region_edit_hotkeys(hwnd: HWND) {
    unsafe {
        for id in [
            HK_EDIT_LEFT,
            HK_EDIT_RIGHT,
            HK_EDIT_UP,
            HK_EDIT_DOWN,
            HK_EDIT_SHIFT_LEFT,
            HK_EDIT_SHIFT_RIGHT,
            HK_EDIT_SHIFT_UP,
            HK_EDIT_SHIFT_DOWN,
        ] {
            let _ = UnregisterHotKey(Some(hwnd), id);
        }
    }
}

/// 鼠标移出窗口（`WM_MOUSELEAVE`，0x02A3）：windows crate 只在 `Win32::UI::Controls`
/// 导出它，这里按 WinUser.h 的定义写死，不为一条消息多开一个 feature。
const WM_MOUSELEAVE: u32 = 0x02A3;

/// 客户区坐标（点击与悬停都用它）。
fn pos(lparam: LPARAM) -> (i32, i32) {
    (
        (lparam.0 & 0xFFFF) as u16 as i16 as i32,
        ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32,
    )
}

fn cursor_screen_pos() -> (i32, i32) {
    let mut pt = POINT::default();
    let _ = unsafe { GetCursorPos(&mut pt) };
    (pt.x, pt.y)
}

/// 让窗口在鼠标移出时收到 `WM_MOUSELEAVE`（悬停底色与气泡都得在移出时撤掉）。
/// 每次移动重设一次：重复调用不会叠加，也不会产生定时器。
fn track_leave(hwnd: HWND) {
    unsafe {
        let mut tme = TRACKMOUSEEVENT {
            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: hwnd,
            dwHoverTime: 0,
        };
        let _ = TrackMouseEvent(&mut tme);
    }
}

/// 以指定去向完成长截图：先补抓一帧，再标记结束。
fn finish_with(win: &mut Win, mode: FinishMode) {
    win.session.tick();
    win.mode = mode;
    win.session.finished = true;
    win.done = true;
}

/// 完成（复制并保存到默认目录）。
fn finish(win: &mut Win) {
    finish_with(win, FinishMode::Copy);
}

/// 完成并直接贴到桌面（F3 / Ctrl+T / Ctrl+2 / 状态条贴图按钮）。
fn finish_pin(win: &mut Win) {
    finish_with(win, FinishMode::Pin);
}

/// 取消按钮按住平移态并恢复原选区。
fn cancel_quick_pan(win: &mut Win, hwnd: HWND) {
    let Some(press) = win.region_btn_press.take() else {
        return;
    };
    unsafe {
        let _ = ReleaseCapture();
    }
    if press.panning {
        win.sync_layout_for_rect(hwnd, press.start_vp);
        if let Some(b) = win.border.as_mut() {
            b.set_rect(press.start_vp);
        }
    }
    win.dirty = true;
}

/// 另存为（LNG）：脱离 `&mut Win` 借用并注销全部全局热键后再弹系统另存为对话框，
/// 避免模态循环重入别名 UB，且用户在文件名框内键入 A/H/J/K/R/E/G/M/Enter/Esc 不会被热键截走。
fn save_as_modal(hwnd: HWND) {
    let (out_w, out_h, dir, name, ext) = {
        let Some(win) = win_from(hwnd) else {
            return;
        };
        if win.menu_open {
            return;
        }
        if win.auto_scroll.is_running() {
            win.pause_auto_scroll(PauseReason::Manual);
        }
        win.hide_tip();
        // 同 Enter：补抓最后一帧，否则最后一屏可能没拼进去
        win.session.tick();
        if win.session.cancelled {
            win.done = true;
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return;
        }
        win.menu_open = true;
        win.session.finished = true;
        let (out_w, out_h) = win.session.output_dimensions();
        let ext = super::default_save_ext(win.save.last_ext.as_deref(), out_w, out_h);
        let save_ctx = crate::output::quick::snapshot_context(out_w, out_h);
        let stem = match win.save.name_template.as_deref() {
            Some(t) => {
                crate::output::quick::file_stem_with_ctx(t, &crate::output::quick::TimeParts::now(), Some(&save_ctx))
            }
            None => crate::output::base_name(win.save.name_style),
        };
        let name = format!("{stem}.{ext}");
        let dir = win
            .save
            .last_dir
            .as_ref()
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_dir())
            .unwrap_or_else(crate::output::default_save_dir);
        let dir = dir.is_dir().then_some(dir);
        (out_w, out_h, dir, name, ext)
    };

    unregister_longshot_hotkeys(hwnd);
    super::window::unregister_hotkeys(hwnd);
    let picked = crate::app::filedlg::pick_save_file(hwnd, dir.as_deref(), &name, &ext);
    let guarded = picked.map(|raw_path| {
        let (path, jpeg_notice) = super::guard_jpeg_save_path(raw_path, out_w, out_h);
        if let Some(msg) = jpeg_notice {
            crate::app::message_box(Some(hwnd), &msg, MB_OK | MB_ICONINFORMATION);
        }
        path
    });
    super::window::register_hotkeys(hwnd);
    register_longshot_hotkeys(hwnd);

    let need_destroy = {
        let Some(win) = win_from(hwnd) else {
            return;
        };
        win.menu_open = false;
        if win.region_edit.is_some() {
            register_region_edit_hotkeys(hwnd);
        }
        match guarded {
            Some(path) => {
                if let Some(e) = path.extension().and_then(|e| e.to_str()) {
                    crate::output::recent::last_save_ext_store(e);
                }
                if let Some(parent) = path.parent() {
                    crate::output::recent::last_save_dir_store(parent);
                }
                win.mode = FinishMode::Save;
                win.save_as = Some(path);
                win.done = true;
                true
            }
            None => {
                win.session.finished = false;
                win.dirty = true;
                false
            }
        }
    };
    redraw(hwnd);
    if need_destroy {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}

/// 窗口过程：定时抓帧拼接，按钮/键位驱动选区调整、预览裁剪联动、精细微滚、完成、另存为、撤销与取消。
pub(super) unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_CREATE => {
            register_longshot_hotkeys(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            unregister_longshot_hotkeys(hwnd);
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_ID);
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if let Some(win) = win_from(hwnd)
                && win.is_quick_panning()
            {
                unsafe {
                    if let Ok(cur) = LoadCursorW(None, IDC_SIZEALL) {
                        SetCursor(Some(cur));
                    }
                }
                return LRESULT(1);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_TIMER => {
            // 悬停延迟到时：一次性定时器先 Kill 再弹气泡
            if wparam.0 == TIP_TIMER {
                if let Some(win) = win_from(hwnd) {
                    unsafe {
                        let _ = KillTimer(Some(hwnd), TIP_TIMER);
                    }
                    if !win.is_quick_panning() && !win.menu_open {
                        win.show_tip();
                    }
                }
                return LRESULT(0);
            }
            if let Some(win) = win_from(hwnd) {
                if win.menu_open {
                    return LRESULT(0);
                }
                let changed = win.tick();
                if changed {
                    win.dirty = true;
                }
                if win.dirty {
                    redraw(hwnd);
                }
                if win.done {
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                }
            }
            LRESULT(0)
        }
        WM_APP_REGION_LIVE => {
            if let Some(win) = win_from(hwnd)
                && let Some(draft) = win.border.as_ref().map(|b| b.current_rect())
            {
                if let Some(edit) = win.region_edit.as_mut() {
                    edit.draft = draft;
                }
                win.sync_layout_for_rect(hwnd, draft);
                win.dirty = true;
                redraw(hwnd);
            }
            LRESULT(0)
        }
        WM_APP_REGION_COMMIT => {
            if win_from(hwnd).is_some_and(|w| w.region_edit.is_some()) {
                Win::commit_region_edit_modal(hwnd);
                redraw(hwnd);
            }
            LRESULT(0)
        }
        WM_APP_CROP_SET => {
            if let Some(win) = win_from(hwnd) {
                let edge = CropEdge::from_wparam(wparam);
                let px = (lparam.0.max(0)) as u32;
                let changed = match edge {
                    CropEdge::Top => win.session.set_crop_top(px),
                    CropEdge::Bottom => win.session.set_crop_bottom(px),
                };
                if changed {
                    win.dirty = true;
                    redraw(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_APP_CROP_DELTA => {
            if let Some(win) = win_from(hwnd) {
                let edge = CropEdge::from_wparam(wparam);
                let delta = lparam.0 as i32;
                let changed = match edge {
                    CropEdge::Top => win.session.adjust_crop_top_by(delta),
                    CropEdge::Bottom => win.session.adjust_crop_bottom_by(delta),
                };
                if changed {
                    win.dirty = true;
                    redraw(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_APP_PREVIEW_REDRAW => {
            if let Some(win) = win_from(hwnd)
                && let Some(preview) = win.preview.as_mut()
            {
                preview.update(&win.session);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            if win_from(hwnd).is_some_and(|w| w.region_edit.is_some()) {
                Win::commit_region_edit_modal(hwnd);
                redraw(hwnd);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (x, y) = pos(lparam);
            enum ClickFollowUp {
                None,
                Capture,
                CommitEditOnly,
                CommitEditThen(Button),
                SaveAs,
            }
            let (follow, need_redraw, need_destroy) = {
                let Some(win) = win_from(hwnd) else {
                    return LRESULT(0);
                };
                if win.menu_open {
                    return LRESULT(0);
                }
                // 按下即收起气泡（与普通截图工具栏一致）；悬停底色保留到鼠标移走
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIP_TIMER);
                }
                win.hide_tip();
                let hit = win.bar.hit(x, y);
                if hit == Some(Button::More) {
                    win.more_btn_down = true;
                    (ClickFollowUp::Capture, false, false)
                } else if hit == Some(Button::AdjustRegion) {
                    if win.region_edit.is_some() {
                        (ClickFollowUp::CommitEditOnly, true, false)
                    } else {
                        win.region_btn_press = Some(RegionBtnPress {
                            start_screen: cursor_screen_pos(),
                            start_vp: win.viewport,
                            draft: win.viewport,
                            panning: false,
                        });
                        win.dirty = true;
                        (ClickFollowUp::Capture, true, false)
                    }
                } else if win.region_edit.is_some()
                    && let Some(btn) = hit
                {
                    if btn == Button::Cancel {
                        win.cancel_region_edit(hwnd);
                        (ClickFollowUp::None, true, false)
                    } else {
                        (ClickFollowUp::CommitEditThen(btn), true, false)
                    }
                } else if hit == Some(Button::SaveAs) {
                    (ClickFollowUp::SaveAs, false, false)
                } else {
                    dispatch_bar_click(win, hit);
                    win.dirty = true;
                    (ClickFollowUp::None, true, win.done)
                }
            };
            match follow {
                ClickFollowUp::Capture => unsafe {
                    let _ = SetCapture(hwnd);
                },
                ClickFollowUp::CommitEditOnly => {
                    Win::commit_region_edit_modal(hwnd);
                }
                ClickFollowUp::CommitEditThen(btn) => {
                    Win::commit_region_edit_modal(hwnd);
                    if btn == Button::SaveAs {
                        save_as_modal(hwnd);
                        return LRESULT(0);
                    }
                    let destroy = if let Some(win) = win_from(hwnd) {
                        dispatch_bar_click(win, Some(btn));
                        win.dirty = true;
                        win.done
                    } else {
                        false
                    };
                    redraw(hwnd);
                    if destroy {
                        unsafe {
                            let _ = DestroyWindow(hwnd);
                        }
                    }
                    return LRESULT(0);
                }
                ClickFollowUp::SaveAs => {
                    save_as_modal(hwnd);
                    return LRESULT(0);
                }
                ClickFollowUp::None => {}
            }
            if need_redraw {
                redraw(hwnd);
            }
            if need_destroy {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (x, y) = pos(lparam);
            let (more_down, open_more, press) = {
                let Some(win) = win_from(hwnd) else {
                    return LRESULT(0);
                };
                if win.more_btn_down {
                    win.more_btn_down = false;
                    let hit_more = !win.menu_open && win.bar.hit(x, y) == Some(Button::More);
                    (true, hit_more, None)
                } else {
                    (false, false, win.region_btn_press.take())
                }
            };
            if more_down {
                unsafe {
                    let _ = ReleaseCapture();
                }
                if open_more {
                    open_more_menu(hwnd);
                }
                return LRESULT(0);
            }
            if let Some(press) = press {
                unsafe {
                    let _ = ReleaseCapture();
                }
                if press.panning {
                    Win::commit_region_modal(hwnd, press.draft);
                } else if let Some(win) = win_from(hwnd) {
                    win.enter_region_edit(hwnd);
                }
                redraw(hwnd);
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            let pan_draft = if let Some(win) = win_from(hwnd) {
                win.more_btn_down = false;
                win.region_btn_press.take().filter(|p| p.panning).map(|p| p.draft)
            } else {
                None
            };
            if let Some(draft) = pan_draft {
                Win::commit_region_modal(hwnd, draft);
                redraw(hwnd);
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let (x, y) = pos(lparam);
            let open_more = win_from(hwnd).is_some_and(|win| !win.menu_open && win.bar.hit(x, y) == Some(Button::More));
            if open_more {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIP_TIMER);
                }
                open_more_menu(hwnd);
            }
            LRESULT(0)
        }
        // 悬停反馈与「调整选区」按钮按住拖动平移
        WM_MOUSEMOVE => {
            let (x, y) = pos(lparam);
            if let Some(win) = win_from(hwnd) {
                if win.menu_open {
                    return LRESULT(0);
                }
                if let Some(press) = win.region_btn_press.as_mut() {
                    let cur = cursor_screen_pos();
                    let dx = cur.0 - press.start_screen.0;
                    let dy = cur.1 - press.start_screen.1;
                    if !press.panning && (dx.abs() > QUICK_PAN_THRESHOLD_PX || dy.abs() > QUICK_PAN_THRESHOLD_PX) {
                        press.panning = true;
                        if win.auto_scroll.is_running() {
                            win.pause_auto_scroll(PauseReason::Manual);
                        }
                        win.hide_tip();
                    }
                    if let Some(press) = win.region_btn_press.as_mut()
                        && press.panning
                    {
                        let next = border::clamp_move(press.start_vp, dx, dy, virtual_screen());
                        if next != press.draft {
                            press.draft = next;
                            if let Some(b) = win.border.as_mut() {
                                b.set_rect(next);
                            }
                            win.sync_layout_for_rect(hwnd, next);
                            win.dirty = true;
                            redraw(hwnd);
                        }
                    }
                    return LRESULT(0);
                }
                let hover = win.bar.hit(x, y);
                if hover != win.hover {
                    win.hover = hover;
                    win.hide_tip();
                    unsafe {
                        if hover.is_some() {
                            // 同 ID 再次 SetTimer 会替换旧定时器（MSDN），无需先 Kill
                            let _ = SetTimer(Some(hwnd), TIP_TIMER, TIP_DELAY_MS, None);
                        } else {
                            let _ = KillTimer(Some(hwnd), TIP_TIMER);
                        }
                    }
                    win.dirty = true;
                    redraw(hwnd);
                }
                // 每一帧都重新声明追踪：重复调用不叠加，只是保持离开通知
                track_leave(hwnd);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            let need_redraw = {
                if let Some(win) = win_from(hwnd)
                    && !win.menu_open
                    && !win.is_quick_panning()
                {
                    win.more_btn_down = false;
                    if win.hover.take().is_some() {
                        unsafe {
                            let _ = KillTimer(Some(hwnd), TIP_TIMER);
                        }
                        win.hide_tip();
                        win.dirty = true;
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            };
            if need_redraw {
                redraw(hwnd);
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            enum KeyFollowUp {
                None,
                CommitEdit,
                SaveAs,
                Destroy,
            }
            let follow = {
                let Some(win) = win_from(hwnd) else {
                    return LRESULT(0);
                };
                if win.menu_open {
                    return LRESULT(0);
                }
                let ctrl = ctrl_down();
                let shift = shift_down();
                let vk = wparam.0 as u32;
                if win.region_edit.is_some() {
                    let step = if shift { 10 } else { 1 };
                    let commit = match vk {
                        0x0D => true,
                        0x4D if !ctrl => true,
                        0x1B => {
                            win.cancel_region_edit(hwnd);
                            false
                        }
                        0x25 => {
                            win.nudge_region_edit(hwnd, -step, 0);
                            false
                        }
                        0x27 => {
                            win.nudge_region_edit(hwnd, step, 0);
                            false
                        }
                        0x26 => {
                            win.nudge_region_edit(hwnd, 0, -step);
                            false
                        }
                        0x28 => {
                            win.nudge_region_edit(hwnd, 0, step);
                            false
                        }
                        _ => false,
                    };
                    if commit {
                        KeyFollowUp::CommitEdit
                    } else {
                        win.dirty = true;
                        KeyFollowUp::None
                    }
                } else if vk == 0x53 && ctrl && !shift {
                    KeyFollowUp::SaveAs
                } else {
                    match vk {
                        0x0D => finish(win),
                        0x72 => finish_pin(win),
                        0x54 | 0x32 if ctrl => finish_pin(win),
                        0x1B => {
                            if win.is_quick_panning() {
                                cancel_quick_pan(win, hwnd);
                            } else {
                                win.session.cancelled = true;
                                win.done = true;
                            }
                        }
                        0x57 if ctrl => {
                            win.session.cancelled = true;
                            win.done = true;
                        }
                        0x5A if ctrl => win.session.undo(),
                        0x53 if ctrl && shift => finish_with(win, FinishMode::QuickSave),
                        0x41 if !ctrl => {
                            let enabled = win.session.toggle_auto_crop();
                            super::persist_auto_crop(enabled);
                        }
                        0x47 if !ctrl && !shift => win.toggle_auto_scroll(),
                        0x48 if !ctrl && !shift => win.toggle_horizontal(),
                        0x4D if !ctrl && !shift => win.enter_region_edit(hwnd),
                        0x4A if !ctrl => {
                            if shift {
                                win.session.restore_bottom();
                            } else {
                                win.session.trim_bottom();
                            }
                        }
                        0x4B if !ctrl => {
                            if shift {
                                win.session.restore_top();
                            } else {
                                win.session.trim_top();
                            }
                        }
                        0x52 if !ctrl => {
                            win.session.reset_crop();
                        }
                        0x45 if !ctrl => finish_with(win, FinishMode::Edit),
                        0x43 if !ctrl && shift => finish_with(win, FinishMode::Ocr),
                        _ => {}
                    }
                    win.dirty = true;
                    if win.done {
                        KeyFollowUp::Destroy
                    } else {
                        KeyFollowUp::None
                    }
                }
            };
            match follow {
                KeyFollowUp::CommitEdit => {
                    Win::commit_region_edit_modal(hwnd);
                    redraw(hwnd);
                }
                KeyFollowUp::SaveAs => save_as_modal(hwnd),
                KeyFollowUp::Destroy => {
                    redraw(hwnd);
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                }
                KeyFollowUp::None => redraw(hwnd),
            }
            LRESULT(0)
        }
        WM_HOTKEY => {
            enum HotkeyFollowUp {
                None,
                CommitEdit,
                SaveAs,
                Destroy,
            }
            let follow = {
                let Some(win) = win_from(hwnd) else {
                    return LRESULT(0);
                };
                if win.menu_open {
                    return LRESULT(0);
                }
                let id = wparam.0 as i32;
                if win.region_edit.is_some() {
                    let commit = match id {
                        HK_ENTER | HK_ADJUST_REGION => true,
                        HK_ESC | HK_CANCEL_CTRL_W => {
                            win.cancel_region_edit(hwnd);
                            false
                        }
                        HK_EDIT_LEFT => {
                            win.nudge_region_edit(hwnd, -1, 0);
                            false
                        }
                        HK_EDIT_RIGHT => {
                            win.nudge_region_edit(hwnd, 1, 0);
                            false
                        }
                        HK_EDIT_UP => {
                            win.nudge_region_edit(hwnd, 0, -1);
                            false
                        }
                        HK_EDIT_DOWN => {
                            win.nudge_region_edit(hwnd, 0, 1);
                            false
                        }
                        HK_EDIT_SHIFT_LEFT => {
                            win.nudge_region_edit(hwnd, -10, 0);
                            false
                        }
                        HK_EDIT_SHIFT_RIGHT => {
                            win.nudge_region_edit(hwnd, 10, 0);
                            false
                        }
                        HK_EDIT_SHIFT_UP => {
                            win.nudge_region_edit(hwnd, 0, -10);
                            false
                        }
                        HK_EDIT_SHIFT_DOWN => {
                            win.nudge_region_edit(hwnd, 0, 10);
                            false
                        }
                        _ => false,
                    };
                    if commit {
                        HotkeyFollowUp::CommitEdit
                    } else {
                        win.dirty = true;
                        HotkeyFollowUp::None
                    }
                } else if id == HK_SAVE {
                    HotkeyFollowUp::SaveAs
                } else {
                    match id {
                        HK_ENTER => finish(win),
                        HK_PIN | HK_PIN_CTRL_T | HK_PIN_CTRL_2 => finish_pin(win),
                        HK_ESC | HK_CANCEL_CTRL_W => {
                            if win.is_quick_panning() {
                                cancel_quick_pan(win, hwnd);
                            } else {
                                win.session.cancelled = true;
                                win.done = true;
                            }
                        }
                        HK_UNDO => win.session.undo(),
                        HK_QUICK_SAVE => finish_with(win, FinishMode::QuickSave),
                        HK_AUTO_CROP => {
                            let enabled = win.session.toggle_auto_crop();
                            super::persist_auto_crop(enabled);
                        }
                        HK_AUTO_SCROLL => win.toggle_auto_scroll(),
                        HK_HORIZONTAL => win.toggle_horizontal(),
                        HK_ADJUST_REGION => win.enter_region_edit(hwnd),
                        HK_MICRO_DOWN => win.micro_scroll(false, -MICRO_WHEEL_DELTA),
                        HK_MICRO_UP => win.micro_scroll(false, MICRO_WHEEL_DELTA),
                        HK_MICRO_RIGHT => win.micro_scroll(true, MICRO_WHEEL_DELTA),
                        HK_MICRO_LEFT => win.micro_scroll(true, -MICRO_WHEEL_DELTA),
                        HK_CROP_BOTTOM => {
                            win.session.trim_bottom();
                        }
                        HK_CROP_BOTTOM_UNDO => {
                            win.session.restore_bottom();
                        }
                        HK_CROP_TOP => {
                            win.session.trim_top();
                        }
                        HK_CROP_TOP_UNDO => {
                            win.session.restore_top();
                        }
                        HK_CROP_RESET => {
                            win.session.reset_crop();
                        }
                        HK_EDIT => finish_with(win, FinishMode::Edit),
                        HK_OCR => finish_with(win, FinishMode::Ocr),
                        _ => {}
                    }
                    win.dirty = true;
                    if win.done {
                        HotkeyFollowUp::Destroy
                    } else {
                        HotkeyFollowUp::None
                    }
                }
            };
            match follow {
                HotkeyFollowUp::CommitEdit => {
                    Win::commit_region_edit_modal(hwnd);
                    redraw(hwnd);
                }
                HotkeyFollowUp::SaveAs => save_as_modal(hwnd),
                HotkeyFollowUp::Destroy => {
                    redraw(hwnd);
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                }
                HotkeyFollowUp::None => redraw(hwnd),
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 定时器 ID 不能撞：1 = 抓帧拍，2 = 气泡延迟。撞了会在抓帧的同时误弹气泡。
    #[test]
    fn timer_ids_are_unique() {
        assert_ne!(TIP_TIMER, TIMER_ID);
    }

    /// 长截图全部热键 ID（基础 + 扩展 + 微滚 + 选区编辑方向键）必须互不冲突。
    #[test]
    fn hotkey_ids_are_unique() {
        let ids = [
            HK_ENTER,
            HK_ESC,
            HK_UNDO,
            HK_SAVE,
            HK_PIN,
            HK_PIN_CTRL_T,
            HK_PIN_CTRL_2,
            HK_CANCEL_CTRL_W,
            HK_QUICK_SAVE,
            HK_AUTO_CROP,
            HK_HORIZONTAL,
            HK_CROP_BOTTOM,
            HK_CROP_BOTTOM_UNDO,
            HK_CROP_TOP,
            HK_CROP_TOP_UNDO,
            HK_CROP_RESET,
            HK_EDIT,
            HK_OCR,
            HK_AUTO_SCROLL,
            HK_ADJUST_REGION,
            HK_MICRO_DOWN,
            HK_MICRO_UP,
            HK_MICRO_RIGHT,
            HK_MICRO_LEFT,
            HK_EDIT_LEFT,
            HK_EDIT_RIGHT,
            HK_EDIT_UP,
            HK_EDIT_DOWN,
            HK_EDIT_SHIFT_LEFT,
            HK_EDIT_SHIFT_RIGHT,
            HK_EDIT_SHIFT_UP,
            HK_EDIT_SHIFT_DOWN,
        ];
        let mut uniq = ids.to_vec();
        uniq.sort_unstable();
        uniq.dedup();
        assert_eq!(uniq.len(), ids.len(), "长截图热键 ID 不应重复：{ids:?}");
    }

    /// 「更多选项」菜单项：校验纵/横裁剪文案、图标、快捷键、勾选态及条件性「重置裁剪」。
    #[test]
    fn more_menu_items_match_vertical_horizontal_and_crop_states() {
        use crate::app::popmenu::MenuIcon;

        let vertical_clean = build_more_menu_items(true, false, 0, 0, false);
        assert_eq!(vertical_clean.len(), 5, "未裁剪时不显示重置裁剪项");
        assert_eq!(vertical_clean[0].text, "自动裁剪（回滚去重）");
        assert_eq!(vertical_clean[0].icon, Some(MenuIcon::Crop));
        assert_eq!(vertical_clean[0].shortcut, "A");
        assert!(vertical_clean[0].checked);
        assert_eq!(vertical_clean[1].text, "横向长截图（左右滚动）");
        assert_eq!(vertical_clean[1].icon, Some(MenuIcon::AlignH));
        assert_eq!(vertical_clean[1].shortcut, "H");
        assert!(!vertical_clean[1].checked);
        assert_eq!(vertical_clean[2].text, "裁去顶部 24px");
        assert!(vertical_clean[2].separator_before);
        assert_eq!(vertical_clean[2].shortcut, "K");
        assert_eq!(vertical_clean[3].text, "裁去底部 24px");
        assert_eq!(vertical_clean[3].shortcut, "J");
        assert_eq!(vertical_clean[4].text, "调整选区");
        assert_eq!(vertical_clean[4].icon, Some(MenuIcon::CustomArea));
        assert_eq!(vertical_clean[4].shortcut, "M");
        assert!(vertical_clean[4].separator_before);
        assert!(!vertical_clean[4].checked);

        let horiz_cropped = build_more_menu_items(false, true, 24, 0, true);
        assert_eq!(horiz_cropped.len(), 6, "存在裁剪边距时应追加重置裁剪项");
        assert!(!horiz_cropped[0].checked);
        assert!(horiz_cropped[1].checked);
        assert_eq!(horiz_cropped[2].text, "裁去左侧 24px");
        assert_eq!(horiz_cropped[3].text, "裁去右侧 24px");
        assert_eq!(horiz_cropped[4].text, "重置裁剪");
        assert_eq!(horiz_cropped[4].icon, Some(MenuIcon::Reset));
        assert_eq!(horiz_cropped[4].shortcut, "R");
        assert!(horiz_cropped[5].checked);
    }
}
