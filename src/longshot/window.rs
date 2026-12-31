// SPDX-License-Identifier: GPL-3.0-only
//! 长截图状态条默认每 90ms 驱动抓帧和拼接，自动滚动期间切换至 45ms 闭环发脉冲。
//! 执行窗口保留目标页面焦点，按键由会话期间注册的全局热键接收。

use std::time::Instant;

use windows::Win32::Foundation::{HINSTANCE, HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    DeleteDC, DeleteObject, GetMonitorInfoW, HBITMAP, HDC, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    MonitorFromRect,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::Ime::{HIMC, ImmAssociateContext};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, HOT_KEY_MODIFIERS, INPUT, INPUT_0, INPUT_MOUSE, MOD_CONTROL, MOUSEEVENTF_HWHEEL,
    MOUSEEVENTF_WHEEL, MOUSEINPUT, RegisterHotKey, SendInput, UnregisterHotKey, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

use super::autoscroll::{Action, AutoScroll, PauseReason};
use super::bar::{self, Bar, Button};
use super::border::{self, Border};
use super::present::redraw;
use super::preview::Preview;
use super::session::Session;
use super::tip::Tip;
use crate::overlay::geometry::SelRect;
use crate::overlay::ui::Ui;
use crate::theme::Palette;

/// 定时器 ID。
pub(super) const TIMER_ID: usize = 1;

/// 全局热键 ID（执行窗口无焦点，键盘走全局热键；Enter/Esc/Ctrl+Z）。
pub(super) const HK_ENTER: i32 = 301;
pub(super) const HK_ESC: i32 = 302;
pub(super) const HK_UNDO: i32 = 303;
pub(super) const HK_SAVE: i32 = 304;
pub(super) const HK_PIN: i32 = 305;
/// 静息态手动滚动的每拍间隔（毫秒）。
const TICK_MS: u32 = 90;
/// 手动滚动活跃期间的自适应每拍间隔（毫秒，~31 FPS，大幅降低快速滚动与矮视口过滚概率）。
const ACTIVE_MANUAL_TICK_MS: u32 = 32;
/// 画面静止后保持高采样率的缓冲时长（毫秒），之后回落至 90ms 静息节拍。
const ACTIVE_MANUAL_HOLD_MS: u128 = 600;
/// 自动滚动运行期间的每拍间隔（毫秒），配合子格脉冲实现连续丝滑推进。
const AUTO_TICK_MS: u32 = 45;
/// 精细微滚的 1/4 格滚轮增量（WHEEL_DELTA / 4 = 30）。
pub(super) const MICRO_WHEEL_DELTA: i32 = 30;

/// 按自动滚动激活状态选择主定时器间隔（毫秒）。
#[cfg_attr(not(test), allow(dead_code))]
fn tick_interval_ms(auto_scrolling: bool) -> u32 {
    if auto_scrolling { AUTO_TICK_MS } else { TICK_MS }
}

/// 结合自动滚动与手动滚动活跃态计算自适应主定时器间隔（毫秒）。
fn adaptive_tick_interval_ms(auto_scrolling: bool, manual_active: bool) -> u32 {
    if auto_scrolling {
        AUTO_TICK_MS
    } else if manual_active {
        ACTIVE_MANUAL_TICK_MS
    } else {
        TICK_MS
    }
}

/// 注册/注销执行窗口的全局热键。
pub(super) fn register_hotkeys(hwnd: HWND) {
    unsafe {
        let _ = RegisterHotKey(Some(hwnd), HK_ENTER, HOT_KEY_MODIFIERS(0), 0x0D);
        let _ = RegisterHotKey(Some(hwnd), HK_ESC, HOT_KEY_MODIFIERS(0), 0x1B);
        let _ = RegisterHotKey(Some(hwnd), HK_UNDO, MOD_CONTROL, 0x5A);
        let _ = RegisterHotKey(Some(hwnd), HK_SAVE, MOD_CONTROL, 0x53);
        let _ = RegisterHotKey(Some(hwnd), HK_PIN, HOT_KEY_MODIFIERS(0), 0x72);
    }
}

pub(super) fn unregister_hotkeys(hwnd: HWND) {
    unsafe {
        let _ = UnregisterHotKey(Some(hwnd), HK_ENTER);
        let _ = UnregisterHotKey(Some(hwnd), HK_ESC);
        let _ = UnregisterHotKey(Some(hwnd), HK_UNDO);
        let _ = UnregisterHotKey(Some(hwnd), HK_SAVE);
        let _ = UnregisterHotKey(Some(hwnd), HK_PIN);
    }
}

/// 完整选区编辑态（单击「调整选区」或按 `M` 进入）。
pub(super) struct RegionEdit {
    pub(super) original: SelRect,
    pub(super) draft: SelRect,
}

/// 在状态条「调整选区」按钮上按下左键的交互状态：拖过 3px 立即平移，未拖过则松开进入编辑态。
pub(super) struct RegionBtnPress {
    pub(super) start_screen: (i32, i32),
    pub(super) start_vp: SelRect,
    pub(super) draft: SelRect,
    pub(super) panning: bool,
}

/// 执行窗口运行时状态。
/// 字段为 `pub(super)`：绘制/上屏在 `present` 模块中实现（控制单文件规模）。
pub(super) struct Win {
    pub(super) hwnd: HWND,
    pub(super) session: Box<Session>,
    pub(super) auto_scroll: AutoScroll,
    direction_confirm: Option<Instant>,
    /// 当前主定时器生效间隔（毫秒），在手动静息 90ms、手动活跃 32ms 与自动滚动 45ms 间切换时重设。
    timer_ms: u32,
    /// 手动模式下最近一次观测到画面变化的时刻，用于动态拉升采样率防过滚。
    last_manual_motion: Option<Instant>,
    /// 手动模式下上一拍帧哈希。
    last_manual_hash: Option<u64>,
    pub(super) viewport: SelRect,
    pub(super) hinstance: HINSTANCE,
    pub(super) ui: Ui,
    /// 视口边框窗口（常规态穿透高亮，编辑态支持内部平移与 8 抓手缩放）。
    pub(super) border: Option<Border>,
    /// 完整选区编辑态（存在时暂停自动滚动与抓帧拼接）。
    pub(super) region_edit: Option<RegionEdit>,
    /// 按住「调整选区」按钮直接拖动平移的瞬时状态。
    pub(super) region_btn_press: Option<RegionBtnPress>,
    /// 拼接结果预览窗（屏幕左右剩余空间放不下时为 None）。
    pub(super) preview: Option<Preview>,
    /// 状态条几何。
    pub(super) bar: Bar,
    /// 悬停中的按钮（对齐）：底色由 `bar::render` 画，气泡由 `tip` 窗弹。
    pub(super) hover: Option<Button>,
    /// 「更多选项」自绘弹出菜单展开标志：展开期间暂停定时抓帧、自动滚动与重绘覆盖。
    pub(super) menu_open: bool,
    /// 「更多选项」按钮左键按下追踪标志：松开时仍落在按钮内才弹出菜单，避免抬键误触菜单底项。
    pub(super) more_btn_down: bool,
    /// 悬浮提示窗（与覆盖层工具栏同一套气泡）。拿不到就只是没有气泡。
    pub(super) tip: Option<Tip>,
    /// 主题调色板（与工具栏一致）。
    pub(super) palette: &'static Palette,
    /// 上屏用内存 DC 与其 DIB。
    pub(super) mem_dc: HDC,
    pub(super) dib_bmp: HBITMAP,
    pub(super) dib_bits: *mut u8,
    /// 状态条像素尺寸。
    pub(super) w: i32,
    pub(super) h: i32,
    /// 是否有待上屏的变更。
    pub(super) dirty: bool,
    /// 会话已结束，可以关窗。
    /// 与 `session.finished` 分开：「另存为」对话框打开期间拼接已停，但窗口要留着做 owner。
    pub(super) done: bool,
    /// 用户通过「另存为」选定的路径（None = 未另存，完成后走自动保存）。
    pub(super) save_as: Option<std::path::PathBuf>,
    /// 结束动作模式（复制 / 贴图 / 另存为 / 快速保存 / 编辑 / OCR）。
    pub(super) mode: super::FinishMode,
    /// 保存偏好快照（文件名模板 / 上次格式 / 上次目录）。
    pub(super) save: crate::settings::SavePrefs,
}

impl Drop for Win {
    fn drop(&mut self) {
        unsafe {
            // 先释放内存 DC（自动解除选入的 DIB 位图），再删除 HBITMAP，避免被选中对象删除失败泄漏句柄。
            if !self.mem_dc.0.is_null() {
                let _ = DeleteDC(self.mem_dc);
            }
            if !self.dib_bmp.0.is_null() {
                let _ = DeleteObject(self.dib_bmp.into());
            }
        }
    }
}

impl Win {
    pub(super) fn is_quick_panning(&self) -> bool {
        self.region_btn_press.as_ref().is_some_and(|p| p.panning)
    }

    pub(super) fn is_adjusting_region(&self) -> bool {
        self.region_edit.is_some() || self.is_quick_panning()
    }

    /// 当前用于状态条定位的活动视口（编辑或快捷平移期间跟踪草稿矩形）。
    pub(super) fn active_viewport(&self) -> SelRect {
        if let Some(edit) = &self.region_edit {
            edit.draft
        } else if let Some(press) = &self.region_btn_press
            && press.panning
        {
            press.draft
        } else {
            self.viewport
        }
    }

    fn cursor_inside_viewport(&self) -> bool {
        let mut cursor = POINT::default();
        unsafe { GetCursorPos(&mut cursor) }.is_ok()
            && self.viewport.x <= cursor.x
            && cursor.x < self.viewport.x + self.viewport.w
            && self.viewport.y <= cursor.y
            && cursor.y < self.viewport.y + self.viewport.h
    }

    fn viewport_dpi_scale(&self) -> f32 {
        let pt = POINT {
            x: self.viewport.x + self.viewport.w / 2,
            y: self.viewport.y + self.viewport.h / 2,
        };
        unsafe {
            let monitor = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
            if !monitor.0.is_null() {
                let (mut dx, mut dy) = (96u32, 96u32);
                if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_ok() && dx > 0 {
                    return (dx as f32 / 96.0).clamp(1.0, 4.0);
                }
            }
        }
        self.ui.scale()
    }

    pub(super) fn tick(&mut self) -> bool {
        if self.is_adjusting_region() || self.menu_open {
            return false;
        }
        if !self.auto_scroll.is_running() {
            let (changed, sample) = self.session.tick_sample();
            if let Some((step, hash)) = sample {
                let hash_changed = self.last_manual_hash.replace(hash).is_some_and(|prev| prev != hash);
                // 仅真实像素变化或成功拼接/回滚裁剪才维持高频采样，静止的失败帧不再把采样锁死在 32ms。
                let active_step = matches!(
                    step,
                    super::engine::Step::Appended { .. } | super::engine::Step::Cropped { .. }
                );
                if active_step || hash_changed {
                    self.last_manual_motion = Some(Instant::now());
                } else if self
                    .last_manual_motion
                    .is_some_and(|at| at.elapsed().as_millis() >= ACTIVE_MANUAL_HOLD_MS)
                {
                    self.last_manual_motion = None;
                }
            } else {
                self.last_manual_motion = None;
            }
            self.sync_timer_cadence();
            return changed;
        }
        let (changed, sample) = self.session.tick_sample();
        let Some((step, hash)) = sample else {
            if self.session.cancelled || self.session.capture_failed {
                self.pause_auto_scroll(PauseReason::CaptureFailed);
            }
            return changed;
        };
        let inside = self.cursor_inside_viewport();
        let shift_held = unsafe { GetAsyncKeyState(VK_SHIFT.0 as i32) } < 0;
        let overshoot = self.session.last_fail() == Some(super::engine::FailKind::Overshoot);
        match self.auto_scroll.observe_with_fail(
            &step,
            hash,
            Instant::now(),
            self.scroll_extent(),
            self.viewport_dpi_scale(),
            inside,
            shift_held,
            overshoot,
        ) {
            Action::Wait => {}
            Action::Wheel(delta) => {
                let signed = if self.session.horizontal() {
                    i32::from(delta)
                } else {
                    -i32::from(delta)
                };
                if send_wheel_input(self.session.horizontal(), signed) {
                    super::debug::log(&format!("autoscroll wheel {delta}"));
                } else {
                    self.pause_auto_scroll(PauseReason::InputRejected);
                }
            }
            Action::ReverseWheel(delta) => {
                let signed = if self.session.horizontal() {
                    -i32::from(delta)
                } else {
                    i32::from(delta)
                };
                if send_wheel_input(self.session.horizontal(), signed) {
                    super::debug::log(&format!("autoscroll reverse recovery {delta}"));
                } else {
                    self.pause_auto_scroll(PauseReason::InputRejected);
                }
            }
            Action::Paused(reason) => {
                self.sync_timer_cadence();
                log_auto_pause(reason);
                self.session.set_notice(reason.message());
            }
        }
        changed
    }

    /// 按自动滚动与手动活跃态动态切换主定时器间隔（自动 45ms、手动活跃 32ms、静息 90ms）。
    fn sync_timer_cadence(&mut self) {
        let manual_active = self
            .last_manual_motion
            .is_some_and(|at| at.elapsed().as_millis() < ACTIVE_MANUAL_HOLD_MS);
        let target = adaptive_tick_interval_ms(self.auto_scroll.is_running(), manual_active);
        if self.timer_ms == target || self.hwnd.0.is_null() {
            return;
        }
        self.timer_ms = target;
        unsafe {
            let _ = SetTimer(Some(self.hwnd), TIMER_ID, target, None);
        }
    }

    fn start_auto_scroll(&mut self) {
        self.auto_scroll.start();
        self.sync_timer_cadence();
        self.session.clear_notice();
        super::debug::log("autoscroll started");
    }

    /// 零钩子精细微滚（Alt+方向键）：向视口中心或视口内当前光标处发送 1/4 格滚轮事件。
    pub(super) fn micro_scroll(&mut self, horizontal: bool, signed_delta: i32) {
        if self.is_adjusting_region() {
            return;
        }
        if self.auto_scroll.is_running() {
            self.pause_auto_scroll(PauseReason::Manual);
        }
        if !self.cursor_inside_viewport() {
            let cx = self.viewport.x + self.viewport.w / 2;
            let cy = self.viewport.y + self.viewport.h / 2;
            let _ = unsafe { SetCursorPos(cx, cy) };
        }
        let _ = send_wheel_input(horizontal, signed_delta);
    }

    /// 滚动方向上的视口长度。
    fn scroll_extent(&self) -> u32 {
        if self.session.horizontal() {
            self.viewport.w as u32
        } else {
            self.viewport.h as u32
        }
    }

    /// 切换横向 / 纵向：自动滚动先停下，已拼内容清空。
    pub(super) fn toggle_horizontal(&mut self) {
        if self.auto_scroll.is_running() {
            self.pause_auto_scroll(PauseReason::Manual);
        }
        if self.session.can_undo()
            && !self
                .direction_confirm
                .take()
                .is_some_and(|at| (300..=3500).contains(&at.elapsed().as_millis()))
        {
            self.direction_confirm = Some(Instant::now());
            self.session
                .set_notice("切换方向会清空拼接，3 秒内再按 H 确认".to_owned());
            return;
        }
        self.direction_confirm = None;
        self.session.toggle_horizontal();
    }

    pub(super) fn toggle_auto_scroll(&mut self) {
        if self.is_adjusting_region() {
            return;
        }
        if self.auto_scroll.is_running() {
            self.pause_auto_scroll(PauseReason::Manual);
        } else if self.session.at_height_limit() {
            self.pause_auto_scroll(PauseReason::HeightLimit);
        } else if self.session.cancelled || self.session.capture_failed {
            self.pause_auto_scroll(PauseReason::CaptureFailed);
        } else {
            // 光标已在视口内时不强行居中，保留用户指向的内嵌可滚动容器。
            let ready = if self.cursor_inside_viewport() {
                true
            } else {
                let center_x = self.viewport.x + self.viewport.w / 2;
                let center_y = self.viewport.y + self.viewport.h / 2;
                unsafe { SetCursorPos(center_x, center_y) }.is_ok()
            };
            if ready {
                self.start_auto_scroll();
            } else {
                self.pause_auto_scroll(PauseReason::InputRejected);
            }
        }
    }

    pub(super) fn pause_auto_scroll(&mut self, reason: PauseReason) {
        self.auto_scroll.pause(reason);
        self.sync_timer_cadence();
        log_auto_pause(reason);
        self.session.set_notice(reason.message());
    }

    /// 进入完整选区编辑态（单击「调整选区」或按 `M`）。
    pub(super) fn enter_region_edit(&mut self, hwnd: HWND) {
        if self.region_edit.is_some() {
            return;
        }
        if self.auto_scroll.is_running() {
            self.pause_auto_scroll(PauseReason::Manual);
        }
        self.session.clear_notice();
        self.hide_tip();
        let orig = self.viewport;
        self.region_edit = Some(RegionEdit {
            original: orig,
            draft: orig,
        });
        super::events::register_region_edit_hotkeys(hwnd);
        if let Some(border) = self.border.as_mut() {
            border.set_edit_mode(true, orig);
        }
        self.dirty = true;
    }

    /// 取消选区编辑态并恢复编辑前选区（不取消整次长截图）。
    pub(super) fn cancel_region_edit(&mut self, hwnd: HWND) {
        let Some(edit) = self.region_edit.take() else {
            return;
        };
        super::events::unregister_region_edit_hotkeys(hwnd);
        if let Some(border) = self.border.as_mut() {
            border.set_edit_mode(false, edit.original);
        }
        self.sync_layout_for_rect(hwnd, edit.original);
        self.dirty = true;
    }

    /// 选区编辑态下用方向键微调草稿选区（1px / Shift+方向键 10px）。
    pub(super) fn nudge_region_edit(&mut self, hwnd: HWND, dx: i32, dy: i32) {
        let Some(edit) = self.region_edit.as_mut() else {
            return;
        };
        let next = border::nudge_rect(edit.draft, dx, dy, virtual_screen());
        if next == edit.draft {
            return;
        }
        edit.draft = next;
        if let Some(border) = self.border.as_mut() {
            border.set_rect(next);
        }
        self.sync_layout_for_rect(hwnd, next);
        self.dirty = true;
    }

    /// 按视口矩形与当前状态文案重新排版状态条并在尺寸变化时重建 DIB 表面。
    /// 较长瞬时提示激活时从静息右边界向左拓宽，避免右侧胶囊与图标按钮在鼠标下位移。
    pub(super) fn sync_bar_for_text(&mut self, vp: SelRect, text: &str) {
        let scr = monitor_work_rect_for_viewport(vp);
        let mut new_bar = bar::layout_for_text(vp.x, vp.w as u32, vp.y, vp.h as u32, scr.y + scr.h, text, self.ui);
        let right = scr.x + scr.w;
        let base_w = self.ui.px(bar::BAR_MIN_W_BASE);
        let base_x = (vp.x + (vp.w - base_w) / 2).clamp(scr.x, (right - base_w).max(scr.x));
        let bar_w = new_bar.rect.w.min(scr.w.max(1));
        new_bar.rect.w = bar_w;
        new_bar.rect.x = (base_x + base_w - bar_w).clamp(scr.x, (right - bar_w).max(scr.x));
        new_bar.rect.y = new_bar.rect.y.clamp(scr.y, (scr.y + scr.h - new_bar.rect.h).max(scr.y));

        if (new_bar.rect.w != self.w || new_bar.rect.h != self.h)
            && let Ok((dc, bmp, bits)) =
                crate::overlay::surface::create_dib_surface(new_bar.rect.w as u32, new_bar.rect.h as u32)
        {
            unsafe {
                if !self.mem_dc.0.is_null() {
                    let _ = DeleteDC(self.mem_dc);
                }
                if !self.dib_bmp.0.is_null() {
                    let _ = DeleteObject(self.dib_bmp.into());
                }
            }
            self.mem_dc = dc;
            self.dib_bmp = bmp;
            self.dib_bits = bits;
            self.w = new_bar.rect.w;
            self.h = new_bar.rect.h;
        }
        self.bar = new_bar;
    }

    /// 实时同步状态条、边框与预览窗到指定视口矩形（拖拽平移/缩放期间调用）。
    pub(super) fn sync_layout_for_rect(&mut self, hwnd: HWND, vp: SelRect) {
        let text = super::present::status_text(self).into_owned();
        self.sync_bar_for_text(vp, &text);
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                self.bar.rect.x,
                self.bar.rect.y,
                self.w,
                self.h,
                SWP_NOACTIVATE,
            );
        }
        // 同步预览窗：放得下则移动/缩放，放不下则暂时收起，重新放得下则重建
        if let Some(preview) = self.preview.as_mut() {
            if !preview.reposition(vp, self.ui) {
                self.preview = None;
            }
        } else {
            self.preview = Preview::spawn(vp, hwnd, self.hinstance, self.palette, self.ui);
        }
    }

    /// 检查提交 `next_vp` 时是否会因横轴尺寸改变清空已有拼接，若需要则返回 `true` 交由外层无借用弹确认框。
    pub(super) fn needs_cross_axis_confirm(&self, next_vp: SelRect) -> bool {
        let cross_changed = if self.session.horizontal() {
            next_vp.h != self.viewport.h
        } else {
            next_vp.w != self.viewport.w
        };
        cross_changed && self.session.can_undo()
    }

    /// 放弃本次选区改动并把边框与状态条复位到旧视口。
    pub(super) fn revert_region_preview(&mut self, hwnd: HWND) {
        self.sync_layout_for_rect(hwnd, self.viewport);
        if let Some(border) = self.border.as_mut() {
            border.set_rect(self.viewport);
        }
        self.dirty = true;
    }

    /// 将最终确认的新选区事务性提交给拼接引擎（不含模态弹窗，确认框由 `commit_region_modal` 提前完成）。
    pub(super) fn apply_committed_region(&mut self, hwnd: HWND, next_vp: SelRect) {
        if next_vp == self.viewport && !self.session.capture_failed {
            self.sync_layout_for_rect(hwnd, next_vp);
            if let Some(border) = self.border.as_mut() {
                border.set_rect(next_vp);
            }
            self.dirty = true;
            return;
        }
        match self
            .session
            .apply_region_change(next_vp.x, next_vp.y, next_vp.w as u32, next_vp.h as u32)
        {
            Ok(_) => {
                self.viewport = next_vp;
                if let Some(border) = self.border.as_mut() {
                    border.set_rect(next_vp);
                }
                self.sync_layout_for_rect(hwnd, next_vp);
            }
            Err(e) => {
                super::debug::log(&format!("region change failed: {e}"));
                let prev = self.viewport;
                if let Some(border) = self.border.as_mut() {
                    border.set_rect(prev);
                }
                self.sync_layout_for_rect(hwnd, prev);
            }
        }
        self.dirty = true;
    }

    /// 脱离 `&mut Win` 借用安全提交选区变更：若需弹横轴重置确认框，先注销全局热键再 `MessageBoxW`，
    /// 避免嵌套模态循环重入别名 UB，且确认框内 Enter/Esc 不再被全局热键吞掉。
    pub(super) fn commit_region_modal(hwnd: HWND, next_vp: SelRect) {
        let need_confirm = {
            let Some(win) = super::present::win_from(hwnd) else {
                return;
            };
            if win.needs_cross_axis_confirm(next_vp) {
                win.menu_open = true;
                true
            } else {
                false
            }
        };
        if need_confirm {
            super::events::unregister_longshot_hotkeys(hwnd);
            unregister_hotkeys(hwnd);
            let answer = unsafe {
                MessageBoxW(
                    Some(hwnd),
                    w!("这个尺寸无法接着已有内容拼接。清空拼接并重新开始吗？"),
                    w!("Loupe"),
                    MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
                )
            };
            register_hotkeys(hwnd);
            super::events::register_longshot_hotkeys(hwnd);
            let Some(win) = super::present::win_from(hwnd) else {
                return;
            };
            win.menu_open = false;
            if answer != IDYES {
                win.revert_region_preview(hwnd);
                return;
            }
            win.apply_committed_region(hwnd, next_vp);
        } else if let Some(win) = super::present::win_from(hwnd) {
            win.apply_committed_region(hwnd, next_vp);
        }
    }

    /// 脱离 `&mut Win` 借用提交完整选区编辑态并恢复常规滚动穿透模式。
    pub(super) fn commit_region_edit_modal(hwnd: HWND) {
        let next = {
            let Some(win) = super::present::win_from(hwnd) else {
                return;
            };
            let Some(edit) = win.region_edit.take() else {
                return;
            };
            super::events::unregister_region_edit_hotkeys(hwnd);
            win.border.as_ref().map(|b| b.current_rect()).unwrap_or(edit.draft)
        };
        Self::commit_region_modal(hwnd, next);
        if let Some(win) = super::present::win_from(hwnd) {
            let vp = win.viewport;
            if let Some(border) = win.border.as_mut() {
                border.set_edit_mode(false, vp);
            }
        }
    }

    /// 悬停延迟到时弹气泡（一次性定时器调用方已 Kill）：锚点是按钮方框，
    /// 垂直参照整条状态条（与覆盖层工具栏一致，见 `tip::bubble_rect`）。
    pub(super) fn show_tip(&mut self) {
        let Some(button) = self.hover else {
            return;
        };
        let Some(anchor) = self.bar.button_box(button) else {
            return;
        };
        if let Some(tip) = self.tip.as_mut() {
            tip.show(button, anchor, &self.bar, self.palette);
        }
    }

    /// 收起气泡（悬停变化 / 鼠标移出 / 按下鼠标）。
    pub(super) fn hide_tip(&mut self) {
        if let Some(tip) = self.tip.as_mut() {
            tip.hide();
        }
    }
}

fn send_wheel_input(horizontal: bool, signed_delta: i32) -> bool {
    let event = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                mouseData: signed_delta as u32,
                dwFlags: if horizontal {
                    MOUSEEVENTF_HWHEEL
                } else {
                    MOUSEEVENTF_WHEEL
                },
                ..Default::default()
            },
        },
    };
    unsafe { SendInput(&[event], size_of::<INPUT>() as i32) == 1 }
}

pub(super) fn virtual_screen() -> SelRect {
    unsafe {
        SelRect {
            x: GetSystemMetrics(SM_XVIRTUALSCREEN),
            y: GetSystemMetrics(SM_YVIRTUALSCREEN),
            w: GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
            h: GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
        }
    }
}

fn log_auto_pause(reason: PauseReason) {
    super::debug::log(&format!("autoscroll paused: {reason:?}"));
}

/// 取选区所在显示器的工作区（避免 L 形或上下错位双屏把状态条放到虚拟桌面的空白空洞中）。
fn monitor_work_rect_for_viewport(vp: SelRect) -> SelRect {
    unsafe {
        let r = RECT {
            left: vp.x,
            top: vp.y,
            right: vp.x.saturating_add(vp.w.max(1)),
            bottom: vp.y.saturating_add(vp.h.max(1)),
        };
        let mon = MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST);
        if !mon.0.is_null() {
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(mon, &mut info).as_bool() {
                let w = (info.rcWork.right - info.rcWork.left).max(1);
                let h = (info.rcWork.bottom - info.rcWork.top).max(1);
                return SelRect {
                    x: info.rcWork.left,
                    y: info.rcWork.top,
                    w,
                    h,
                };
            }
        }
    }
    virtual_screen()
}

/// 执行窗口结果：结束去向 + 拼接图 + 另存为选定路径 + 最终视口坐标。
pub struct Outcome {
    /// 结束去向。
    pub mode: super::FinishMode,
    /// 拼接结果（已应用手动上下裁剪）。
    pub pixmap: tiny_skia::Pixmap,
    /// 用户通过「另存为」选定的路径；仅 `FinishMode::Save` 时为 `Some`。
    pub save_as: Option<std::path::PathBuf>,
    /// 结束时的最终视口 `(x, y, w, h)`（用户调整选区后用于正确的贴图落点与 DPI 计算）。
    pub viewport: (i32, i32, u32, u32),
}

/// 长截图会话启动选项：拼接高度上限、自动裁剪初值与纯色边距自动裁剪开关。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunOptions {
    pub max_height: u32,
    pub auto_crop: bool,
    pub trim_margin: bool,
}

/// 启动长截图执行并阻塞到完成/取消。完成后返回拼接结果；取消返回 None。
#[allow(clippy::too_many_arguments)]
pub fn run_with_options(
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    hinstance: HINSTANCE,
    opts: RunOptions,
    palette: &'static Palette,
    ui_scale: crate::settings::UiScale,
    save: crate::settings::SavePrefs,
) -> Option<Outcome> {
    let mut session = match Session::new(x, y, w, h, opts.max_height) {
        Ok(s) => s,
        Err(e) => {
            crate::app::message_box(None, &format!("长截图初始化失败：{e}"), MB_OK | MB_ICONERROR);
            return None;
        }
    };
    session.set_auto_crop_silent(opts.auto_crop);

    // 界面缩放：与截图覆盖层同一设置（手动倍率或按光标所在显示器自动）
    let ui = Ui::resolve(ui_scale);

    let viewport = SelRect {
        x,
        y,
        w: w as i32,
        h: h as i32,
    };
    // 视口边框：提前创建让用户立刻看到截取范围。
    let mut border = Border::spawn(viewport, hinstance, palette, ui);

    unsafe {
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(super::events::wndproc),
            hInstance: hinstance,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: w!("loupe.longshot"),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let scr = monitor_work_rect_for_viewport(viewport);
        let init_text = format!("{} px", session.display_extent());
        let mut bar = bar::layout_for_text(x, w, y, h, scr.y + scr.h, &init_text, ui);
        let right = scr.x + scr.w;
        bar.rect.x = bar.rect.x.clamp(scr.x, (right - bar.rect.w).max(scr.x));
        bar.rect.y = bar.rect.y.clamp(scr.y, (scr.y + scr.h - bar.rect.h).max(scr.y));
        // 预览窗：在视口左右剩余空间显示拼接缩略图（放不下则不显示，长截图照常）。
        // 先于状态条创建，让状态条在 Z 序上位于预览之上。
        let mut preview = Preview::spawn(viewport, HWND::default(), hinstance, palette, ui);
        let (bw, bh) = (bar.rect.w, bar.rect.h);
        let (bx, by) = (bar.rect.x, bar.rect.y);

        let hwnd = CreateWindowExW(
            // WS_EX_LAYERED：UpdateLayeredWindow 提交带圆角透明的像素（与工具栏一致）；
            // WS_EX_NOACTIVATE：不抢焦点（手动模式下用户自行在目标页面滚动，状态条不抢焦点）。
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("loupe.longshot"),
            w!("长截图"),
            WS_POPUP,
            bx,
            by,
            bw,
            bh,
            None,
            None,
            Some(hinstance),
            None,
        )
        .map_err(|e| {
            crate::app::message_box(None, &format!("创建长截图窗口失败：{e}"), MB_OK | MB_ICONERROR);
        })
        .ok()?;
        // 绑定主状态条句柄给边框窗与预览窗，便于双向回调
        if let Some(b) = border.as_mut() {
            b.set_owner(hwnd);
        }
        if let Some(p) = preview.as_mut() {
            p.set_owner(hwnd);
        }
        // DWM 抓帧隔离：状态条就算被拖到滚动区域上方也不会被截进画面。
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        // 执行窗口禁输入法：中文 IME 会截走 Enter/Esc/Space 等按键。
        let _ = ImmAssociateContext(hwnd, HIMC(std::ptr::null_mut()));

        let (mem_dc, dib_bmp, dib_bits) = crate::overlay::surface::create_dib_surface(bw as u32, bh as u32).ok()?;
        // 悬浮提示窗：与状态条同一个分层窗口族（不抢焦点、鼠标穿透），拿不到只少一个气泡。
        let tip = Tip::create(hinstance, ui);
        let win = Box::new(Win {
            hwnd,
            session: Box::new(session),
            auto_scroll: AutoScroll::default(),
            direction_confirm: None,
            timer_ms: TICK_MS,
            last_manual_motion: None,
            last_manual_hash: None,
            viewport,
            hinstance,
            ui,
            border,
            region_edit: None,
            region_btn_press: None,
            preview,
            bar,
            hover: None,
            menu_open: false,
            more_btn_down: false,
            tip,
            palette,
            mem_dc,
            dib_bmp,
            dib_bits,
            w: bw,
            h: bh,
            dirty: true,
            done: false,
            save_as: None,
            mode: super::FinishMode::Copy,
            save,
        });
        let raw = Box::into_raw(win);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            bx,
            by,
            bw,
            bh,
            SWP_SHOWWINDOW | SWP_NOACTIVATE,
        );
        register_hotkeys(hwnd);
        let _ = SetTimer(Some(hwnd), TIMER_ID, TICK_MS, None);
        // 首帧立即上屏。
        redraw(hwnd);

        let mut msg = MSG::default();
        loop {
            let ret = GetMessageW(&mut msg, None, 0, 0);
            if ret.0 <= 0 {
                break;
            }
            let _ = TranslateMessage(&msg);
            let _ = DispatchMessageW(&msg);
            if msg.hwnd == hwnd && msg.message == WM_DESTROY {
                break;
            }
        }

        // 局部持有 Box 指针，不重新查询窗口 userdata（销毁后不可靠，见 app 模块教训）。
        let result = if !(*raw).session.cancelled {
            (*raw)
                .session
                .result()
                .inspect_err(|error| crate::app::message_box(None, error, MB_OK | MB_ICONERROR))
                .ok()
                .map(|pixmap| {
                    let pixmap = if opts.trim_margin {
                        super::trim_solid_margins(
                            &pixmap,
                            super::trim::DEFAULT_SOLID_MARGIN_TOL,
                            super::trim::DEFAULT_MIN_KEEP_DIM,
                            super::trim::DEFAULT_MIN_KEEP_DIM,
                        )
                    } else {
                        pixmap
                    };
                    let vp = (*raw).viewport;
                    Outcome {
                        mode: (*raw).mode,
                        pixmap,
                        save_as: (*raw).save_as.take(),
                        viewport: (vp.x, vp.y, vp.w.max(1) as u32, vp.h.max(1) as u32),
                    }
                })
        } else {
            None
        };
        unregister_hotkeys(hwnd);
        let _ = Box::from_raw(raw);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timer_cadence_switches_between_manual_and_auto_scroll() {
        assert_eq!(TICK_MS, 90);
        assert_eq!(AUTO_TICK_MS, 45);
        assert_eq!(ACTIVE_MANUAL_TICK_MS, 32);
        assert_eq!(tick_interval_ms(false), 90);
        assert_eq!(tick_interval_ms(true), 45);
        assert_eq!(adaptive_tick_interval_ms(false, false), 90);
        assert_eq!(adaptive_tick_interval_ms(false, true), 32);
        assert_eq!(adaptive_tick_interval_ms(true, false), 45);
        assert_eq!(adaptive_tick_interval_ms(true, true), 45);
    }
}
