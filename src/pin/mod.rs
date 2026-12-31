// SPDX-License-Identifier: GPL-3.0-only
//! 贴图（~6 + VIP 增强套件）：分层置顶窗口、拖拽/边缘等比缩放、透明度、多类型剪贴板与动图贴图、
//! 实时 DWM 窗口贴图、磁盘会话持久化、右键 ROI 裁切、OLE 文件拖出、非破坏性标注、历史恢复与多贴图对齐。
//! 窗口统一在主线程创建（贴图生命周期超出截图/覆盖层线程），
//! 覆盖层通过主窗口的交付队列转移裁剪图和可编辑对象。
//!
//! 文件分工：`window` 窗口状态与上屏、`wndproc` 消息分发、`border` 阴影与边框烘焙、
//! `menu` 主题右键菜单、`clipboard` 剪贴板读图/文件/文本、`card` 色卡与便签渲染、
//! `history` 已关闭贴图栈、`persist` 会话落盘恢复、`anim` GIF/WebP 动图播放、
//! `live` 实时 DWM 窗口贴图、`drag_out` OLE 文件拖出、`roi` 边缘缩放与局部裁切、
//! `tools` 表格/文档/条码/取色/Base64 与多贴图对齐、`scale` 像素变换、`dib` DIB 辅助。

mod anim;
mod arrange;
mod border;
mod card;
pub mod clipboard; // tests 用
mod compare;
mod intake;
mod payload;
mod restore;
mod retake;
mod visibility;
pub(crate) use retake::{Source, bind_source};
mod dib;
mod drag_out;
mod edit;
mod file_card;
mod fx;
pub mod group;
mod history;
mod keys;
pub mod live;
mod menu;
mod ocr_view;
mod passthrough;
pub mod persist;
mod place;
mod roi;
#[allow(dead_code)] // `scale::extract_content` 仅由其回归测试保留，贴图导出统一走无损 `self.raw`
mod scale;
mod scroll;
mod thumb;
pub mod tidy;
mod tools;
mod transform;
mod window;
mod wndproc;
mod zoom;

#[allow(unused_imports)]
pub use live::{create_live_window, pin_window_under_cursor};
pub use passthrough::{any as any_passthrough, clear_all as clear_all_passthrough};
#[allow(unused_imports)]
pub use persist::{restore_session, save_session};
pub(crate) use scale::resample as resample_pixmap;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use tiny_skia::Pixmap;
use windows::Win32::Foundation::{GlobalFree, HGLOBAL, HINSTANCE, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GWLP_USERDATA, GetCursorPos, GetSystemMetrics, GetWindowLongPtrW, GetWindowRect, HWND_NOTOPMOST,
    HWND_TOPMOST, IsWindow, IsWindowVisible, MB_ICONERROR, MB_OK, PostMessageW, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SetWindowPos, ShowWindow, WM_CLOSE,
};

use crate::app::message_box;
use crate::settings::PinPosition;

/// 贴图数量上限。
pub const MAX_PINS: usize = 20;

/// 多贴图对齐默认间距（物理像素）。
const ALIGN_GAP_PX: i32 = 12;
/// 散开整理工作区四周留白与贴图间距（物理像素）。
const TIDY_MARGIN_PX: i32 = 16;
const TIDY_GAP_PX: i32 = 12;

/// 贴图内边框切换快捷键（非全局；贴图窗口聚焦时生效，默认 PixPin 键位 Y）。
static BORDER_KEY: Mutex<(u32, u32)> = Mutex::new((0x59, 0)); // 默认 Y

/// 设置贴图边框快捷键（App 启动/改键时下发）。
pub fn set_border_key(vk: u32, mods: u32) {
    *BORDER_KEY.lock().unwrap_or_else(|e| e.into_inner()) = (vk, mods);
}

/// 当前贴图边框快捷键。
pub(super) fn border_key() -> (u32, u32) {
    *BORDER_KEY.lock().unwrap_or_else(|e| e.into_inner())
}

/// 双击贴图是否切换为缩略图折叠（true = 缩略图折叠，false = 关闭贴图）。
static PIN_DBLCLICK_THUMB: AtomicBool = AtomicBool::new(true);

pub fn set_double_click_thumbnail(v: bool) {
    PIN_DBLCLICK_THUMB.store(v, Ordering::Relaxed);
}

pub(super) fn double_click_thumbnail() -> bool {
    PIN_DBLCLICK_THUMB.load(Ordering::Relaxed)
}

/// 新建贴图是否默认跨虚拟桌面显示（true = 全虚拟桌面可见，false = 仅当前虚拟桌面可见）。
static PIN_ALL_DESKTOPS: AtomicBool = AtomicBool::new(true);

pub fn set_all_desktops_default(v: bool) {
    PIN_ALL_DESKTOPS.store(v, Ordering::Relaxed);
}

pub(super) fn all_desktops_default() -> bool {
    PIN_ALL_DESKTOPS.load(Ordering::Relaxed)
}

/// 同步更新默认配置缓存以及所有存活贴图的虚拟桌面作用域（设置面板切换时立即生效）。
pub(crate) fn sync_desktop_scope(all_desktops: bool) {
    PIN_ALL_DESKTOPS.store(all_desktops, Ordering::Relaxed);
    for h in pins().clone() {
        let hwnd = HWND(h as *mut _);
        unsafe {
            if IsWindow(Some(hwnd)).as_bool()
                && let Some(win) = dib::pin_from(hwnd)
            {
                win.set_all_desktops(all_desktops);
            }
        }
    }
}

/// 是否启用拖拽贴图摇晃隐藏/恢复其他贴图（Aero Shake）。
static PIN_SHAKE_HIDE_OTHERS: AtomicBool = AtomicBool::new(true);

pub fn set_shake_hide_others(v: bool) {
    PIN_SHAKE_HIDE_OTHERS.store(v, Ordering::Relaxed);
}

pub(super) fn shake_hide_others_enabled() -> bool {
    PIN_SHAKE_HIDE_OTHERS.load(Ordering::Relaxed)
}

/// 被当前摇晃手势临时隐藏的贴图句柄集合（用于再次摇晃精准恢复）。
static SHAKE_HIDDEN: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// 贴图拖拽水平摇晃判定阈值：单程位移 >= 24px、650ms 内 >= 3 次换向，触发后 900ms 冷却防抖。
const SHAKE_MIN_LEG_PX: i32 = 24;
const SHAKE_REVERSALS_REQUIRED: usize = 3;
const SHAKE_WINDOW_MS: u64 = 650;
const SHAKE_COOLDOWN_MS: u64 = 900;

/// 进程单调毫秒时钟（用于摇晃检测时间窗）。
pub(super) fn monotonic_ms() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// 纯 Rust 水平摇晃手势检测器（拖拽贴图时快速左右摇晃隐藏/恢复其他贴图）。
#[derive(Clone, Debug, Default)]
pub(super) struct ShakeDetector {
    anchor_x: Option<i32>,
    extreme_x: i32,
    dir: i8,
    reversals: Vec<u64>,
    cooldown_until_ms: u64,
}

impl ShakeDetector {
    /// 拖拽开始或结束时清空当前轨迹（保留冷却窗口防止单次摇晃二次触发）。
    pub(super) fn reset_drag(&mut self) {
        self.anchor_x = None;
        self.extreme_x = 0;
        self.dir = 0;
        self.reversals.clear();
    }

    /// 喂入拖拽中的当前屏幕水平坐标 `x` 与单调毫秒时间戳 `now_ms`，命中摇晃手势返回 `true`。
    pub(super) fn feed(&mut self, x: i32, now_ms: u64) -> bool {
        if now_ms < self.cooldown_until_ms {
            self.anchor_x = Some(x);
            self.extreme_x = x;
            self.dir = 0;
            self.reversals.clear();
            return false;
        }
        self.reversals
            .retain(|&ts| now_ms.saturating_sub(ts) <= SHAKE_WINDOW_MS);
        let Some(anchor) = self.anchor_x else {
            self.anchor_x = Some(x);
            self.extreme_x = x;
            self.dir = 0;
            return false;
        };
        match self.dir {
            0 => {
                let delta = x - anchor;
                if delta >= SHAKE_MIN_LEG_PX {
                    self.dir = 1;
                    self.extreme_x = x;
                } else if delta <= -SHAKE_MIN_LEG_PX {
                    self.dir = -1;
                    self.extreme_x = x;
                }
            }
            1 => {
                if x > self.extreme_x {
                    self.extreme_x = x;
                } else if self.extreme_x - x >= SHAKE_MIN_LEG_PX {
                    self.dir = -1;
                    self.anchor_x = Some(self.extreme_x);
                    self.extreme_x = x;
                    self.reversals.push(now_ms);
                }
            }
            _ => {
                if x < self.extreme_x {
                    self.extreme_x = x;
                } else if x - self.extreme_x >= SHAKE_MIN_LEG_PX {
                    self.dir = 1;
                    self.anchor_x = Some(self.extreme_x);
                    self.extreme_x = x;
                    self.reversals.push(now_ms);
                }
            }
        }
        if self.reversals.len() >= SHAKE_REVERSALS_REQUIRED {
            self.reversals.clear();
            self.dir = 0;
            self.anchor_x = Some(x);
            self.extreme_x = x;
            self.cooldown_until_ms = now_ms.saturating_add(SHAKE_COOLDOWN_MS);
            return true;
        }
        false
    }
}

/// 摇晃触发：隐藏除 `keep` 外的其他可见贴图，或恢复此前因摇晃隐藏的贴图集合。
pub(super) fn on_pin_shake(keep: HWND) {
    if !shake_hide_others_enabled() || count() < 2 {
        return;
    }
    let live = pins().clone();
    let to_restore: Vec<usize> = {
        let mut hidden = SHAKE_HIDDEN.lock().unwrap_or_else(|e| e.into_inner());
        hidden.retain(|h| live.contains(h));
        if hidden.is_empty() {
            Vec::new()
        } else {
            std::mem::take(&mut *hidden)
        }
    };
    if !to_restore.is_empty() {
        ALL_HIDDEN.store(false, Ordering::Relaxed);
        let mut restored = 0usize;
        for h in to_restore {
            let target = HWND(h as *mut _);
            unsafe {
                if IsWindow(Some(target)).as_bool() {
                    let _ = ShowWindow(target, SW_SHOWNOACTIVATE);
                    if let Some(win) = dib::pin_from(target) {
                        let _ = SetWindowPos(
                            target,
                            Some(win.topmost_hwnd()),
                            0,
                            0,
                            0,
                            0,
                            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                        );
                    }
                    restored += 1;
                }
            }
        }
        if restored > 0
            && let Some(win) = unsafe { dib::pin_from(keep) }
        {
            win.show_toast(format!("已恢复 {restored} 张贴图"));
        }
        return;
    }

    let mut newly_hidden = Vec::new();
    for h in live {
        let target = HWND(h as *mut _);
        if target == keep {
            continue;
        }
        unsafe {
            if IsWindow(Some(target)).as_bool() && IsWindowVisible(target).as_bool() {
                let _ = ShowWindow(target, SW_HIDE);
                newly_hidden.push(h);
            }
        }
    }
    if !newly_hidden.is_empty() {
        let n = newly_hidden.len();
        *SHAKE_HIDDEN.lock().unwrap_or_else(|e| e.into_inner()) = newly_hidden;
        if let Some(win) = unsafe { dib::pin_from(keep) } {
            win.show_toast(format!("已隐藏 {n} 张其他贴图（再次摇晃恢复）"));
        }
    }
}

/// 贴图菜单与色卡/便签使用的已解析主题（0 = Light，1 = Dark，2 = 未下发时按系统回退）。
static PIN_THEME: AtomicU8 = AtomicU8::new(2);

/// 由 `App` 在启动、系统主题切换与设置变更时同步当前解析后的主题。
pub fn set_theme(theme: crate::theme::Theme) {
    let v = match theme {
        crate::theme::Theme::Light => 0,
        crate::theme::Theme::Dark => 1,
    };
    PIN_THEME.store(v, Ordering::Relaxed);
}

/// 当前贴图右键菜单与文本/色卡渲染调色板。
pub(super) fn theme_palette() -> &'static crate::theme::Palette {
    let theme = match PIN_THEME.load(Ordering::Relaxed) {
        0 => crate::theme::Theme::Light,
        1 => crate::theme::Theme::Dark,
        _ => crate::theme::system_theme(),
    };
    crate::theme::palette(theme)
}

/// 是否处于「隐藏全部贴图」状态（`Ctrl+Shift+2` 或托盘菜单切换）。
static ALL_HIDDEN: AtomicBool = AtomicBool::new(false);

/// 当前是否已隐藏全部贴图（供托盘菜单决定文案「隐藏全部贴图」/「显示全部贴图」）。
pub fn all_hidden() -> bool {
    ALL_HIDDEN.load(Ordering::Relaxed)
}

/// 存活贴图窗口句柄（close_all / 隐藏切换 / 数量统计）。HWND 非 Send，存原生指针值。
static PINS: Mutex<Vec<usize>> = Mutex::new(Vec::new());

pub(super) fn pins() -> std::sync::MutexGuard<'static, Vec<usize>> {
    PINS.lock().unwrap_or_else(|e| e.into_inner())
}

/// 当前存活贴图数量。
pub fn count() -> usize {
    pins().len()
}

/// 可恢复的已关闭贴图数量。
pub fn history_count() -> usize {
    history::count()
}

pub(crate) fn flush_closed_history() {
    history::flush();
}

pub(super) fn register_hwnd(hwnd: HWND) {
    pins().push(hwnd.0 as usize);
}

/// 窗口销毁时从列表移除（由 wndproc.rs WM_NCDESTROY 调用）。
pub(super) fn unregister_hwnd(hwnd: HWND) {
    passthrough::unregister(hwnd);
    tidy::remove_from_snapshot(hwnd.0 as isize);
    let raw = hwnd.0 as usize;
    let remaining = {
        let mut list = pins();
        list.retain(|&h| h != raw);
        if list.is_empty() {
            ALL_HIDDEN.store(false, Ordering::Relaxed);
        }
        list.clone()
    };
    let to_restore = {
        let mut sh = SHAKE_HIDDEN.lock().unwrap_or_else(|e| e.into_inner());
        sh.retain(|&h| h != raw && remaining.contains(&h));
        let any_visible = remaining
            .iter()
            .any(|&h| unsafe { IsWindowVisible(HWND(h as *mut _)).as_bool() });
        if !sh.is_empty() && !any_visible {
            std::mem::take(&mut *sh)
        } else {
            Vec::new()
        }
    };
    for h in to_restore {
        let target = HWND(h as *mut _);
        unsafe {
            if IsWindow(Some(target)).as_bool() {
                let _ = ShowWindow(target, SW_SHOWNOACTIVATE);
                if let Some(win) = dib::pin_from(target) {
                    let _ = SetWindowPos(
                        target,
                        Some(win.topmost_hwnd()),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
            }
        }
    }
}

/// 从像素图创建贴图窗口。
/// `place` 决定定位：Original 时用 `at`（选区内容屏幕位置），Center 或无 `at` 时居中。
/// `show_border`：是否烘焙悬浮阴影与 1px 细边框。
pub fn create(
    pixmap: Pixmap,
    hinstance: HINSTANCE,
    place: PinPosition,
    at: Option<(i32, i32)>,
    show_border: bool,
) -> Result<HWND, String> {
    create_document(
        pixmap,
        Vec::new(),
        hinstance,
        place,
        at,
        show_border,
        Recognition::Quiet,
        false,
    )
}

pub(crate) enum Recognition {
    Quiet,
    Interactive,
    Ready(crate::ocr::OcrDocument),
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn create_document(
    clean_pixmap: Pixmap,
    objects: Vec<crate::editor::Object>,
    hinstance: HINSTANCE,
    place: PinPosition,
    at: Option<(i32, i32)>,
    show_border: bool,
    ocr: Recognition,
    private: bool,
) -> Result<HWND, String> {
    if !clipboard::is_valid_pin_pixmap(&clean_pixmap) {
        return Err("图像为空或尺寸过小".into());
    }
    if pins().len() >= MAX_PINS {
        message_box(
            None,
            &format!("贴图数量已达上限（{MAX_PINS} 张）。\n请关闭部分贴图后再试。"),
            MB_OK | MB_ICONERROR,
        );
        return Err("数量上限".into());
    }
    let show_border = border::default_border_for_pixmap(&clean_pixmap, show_border);
    let min_side = border::min_interactive_frame_px();
    let pad = border::safe_pad_for_size(clean_pixmap.width(), clean_pixmap.height(), show_border, min_side) as i32;
    let raw_win_size = (
        clean_pixmap.width() + pad as u32 * 2,
        clean_pixmap.height() + pad as u32 * 2,
    );
    let work = place::work_area_for(place, at);
    let fit = scroll::compute_initial_viewport_fit(raw_win_size.0, raw_win_size.1, work.2, work.3);
    let win_size = (fit.scaled_w as i32, fit.viewport_h as i32);
    let win_at = at.map(|(x, y)| (x.saturating_sub(pad), y.saturating_sub(pad)));
    let resolved = place::resolve(place, win_at, win_size, pins().len() as i32);
    let (px, py) = if fit.is_scrollable() {
        place::clamp_tall_origin(work, resolved, win_size)
    } else {
        resolved
    };
    let hwnd = window::spawn_with_objects(clean_pixmap, objects, hinstance, px, py, show_border, private)?;
    register_hwnd(hwnd);
    let mut focus = false;
    if let Some(pin) = unsafe { dib::pin_from(hwnd) } {
        if let Recognition::Ready(doc) = ocr {
            pin.show_document(doc);
            focus = true;
        } else if matches!(ocr, Recognition::Interactive) && !private {
            pin.start_ocr();
            focus = pin.ocr_active_interactive();
        } else {
            pin.start_quiet_ocr();
        }
    }
    if focus {
        window::focus_pin(hwnd);
    }
    Ok(hwnd)
}

/// 在指定窗口左上角创建贴图窗口（用于重复剪贴板贴图级联错开，避免像素级完全重叠）。
fn create_at_window_pos(
    pixmap: Pixmap,
    hinstance: HINSTANCE,
    win_pos: (i32, i32),
    show_border: bool,
) -> Result<HWND, String> {
    if !clipboard::is_valid_pin_pixmap(&pixmap) {
        return Err("图像为空或尺寸过小".into());
    }
    if pins().len() >= MAX_PINS {
        message_box(
            None,
            &format!("贴图数量已达上限（{MAX_PINS} 张）。\n请关闭部分贴图后再试。"),
            MB_OK | MB_ICONERROR,
        );
        return Err("数量上限".into());
    }
    let show_border = border::default_border_for_pixmap(&pixmap, show_border);
    let hwnd = window::spawn(pixmap, hinstance, win_pos.0, win_pos.1, show_border)?;
    register_hwnd(hwnd);
    Ok(hwnd)
}

/// 从本地图片或动图文件创建贴图（支持静态 PNG/JPG/BMP/WebP 与动态 GIF/WebP）。
pub fn create_from_file(
    path: &Path,
    hinstance: HINSTANCE,
    place: PinPosition,
    show_border: bool,
) -> Result<HWND, String> {
    create_from_file_at(path, hinstance, place, None, show_border)
}

pub(crate) fn create_from_file_at(
    path: &Path,
    hinstance: HINSTANCE,
    place: PinPosition,
    at: Option<(i32, i32)>,
    show_border: bool,
) -> Result<HWND, String> {
    if pins().len() >= MAX_PINS {
        message_box(
            None,
            &format!("贴图数量已达上限（{MAX_PINS} 张）。\n请关闭部分贴图后再试。"),
            MB_OK | MB_ICONERROR,
        );
        return Err("数量上限".into());
    }
    match anim::load_image_from_path(path)? {
        anim::LoadedImage::Static(pm) => create(pm, hinstance, place, at, show_border),
        anim::LoadedImage::Animated(pin_anim) => {
            let (fw, fh) = pin_anim
                .frames
                .first()
                .map(|f| (f.raw_premul.width(), f.raw_premul.height()))
                .ok_or_else(|| "动图为空".to_string())?;
            let min_side = border::min_interactive_frame_px();
            let pad = border::safe_pad_for_size(fw, fh, show_border, min_side) as i32;
            let raw_win_size = (fw + pad as u32 * 2, fh + pad as u32 * 2);
            let work = place::work_area_for(place, at);
            let fit = scroll::compute_initial_viewport_fit(raw_win_size.0, raw_win_size.1, work.2, work.3);
            let win_size = (fit.scaled_w as i32, fit.viewport_h as i32);
            let win_at = at.map(|(x, y)| (x.saturating_sub(pad), y.saturating_sub(pad)));
            let resolved = place::resolve(place, win_at, win_size, pins().len() as i32);
            let (px, py) = if fit.is_scrollable() {
                place::clamp_tall_origin(work, resolved, win_size)
            } else {
                resolved
            };
            let hwnd = window::spawn_animated(pin_anim, hinstance, px, py, show_border)?;
            register_hwnd(hwnd);
            Ok(hwnd)
        }
    }
}

/// 从文本生成离线 280×280 二维码并打开为贴图窗口。
pub fn create_qr_pin(text: &str, hinstance: HINSTANCE, place: PinPosition, show_border: bool) -> Result<HWND, String> {
    create_qr_pin_with_privacy(text, hinstance, place, show_border, false)
}

/// 从文本生成离线 280×280 二维码贴图，支持继承来源的隐私属性（私密贴图不进关闭历史与会话持久化）。
pub fn create_qr_pin_with_privacy(
    text: &str,
    hinstance: HINSTANCE,
    place: PinPosition,
    show_border: bool,
    private: bool,
) -> Result<HWND, String> {
    let fg = [20, 20, 19, 255];
    let bg = [250, 249, 245, 255];
    let pm = crate::ocr::qr_gen::generate_qr_pixmap(text, 280, fg, bg)?;
    create_document(
        pm,
        Vec::new(),
        hinstance,
        place,
        None,
        show_border,
        Recognition::Quiet,
        private,
    )
}

pub use restore::*;

pub use visibility::*;

pub use arrange::*;

pub use intake::*;

fn post_to_main(msg: u32, hwnd: HWND) {
    unsafe {
        let Ok(main) = FindWindowW(crate::app::WINDOW_CLASS, None) else {
            return;
        };
        let _ = PostMessageW(Some(main), msg, WPARAM(hwnd.0 as usize), LPARAM(0));
    }
}

/// 贴图窗口按空格 / 右键「编辑标注」→ 请求主窗口进入标注编辑。
pub(super) fn request_edit(hwnd: HWND) {
    post_to_main(crate::app::WM_PIN_EDIT_REQUEST, hwnd);
}

/// 贴图窗口按 `Ctrl+S` / 右键「保存图像」→ 请求主窗口弹原生保存对话框。
pub(super) fn request_save(hwnd: HWND) {
    post_to_main(crate::app::WM_PIN_SAVE_REQUEST, hwnd);
}

/// 读取贴图内容像素与内容屏幕矩形（编辑前）：(x, y, w, h, 内容像素)。
pub fn read_for_edit(hwnd: HWND) -> Option<(i32, i32, u32, u32, Pixmap)> {
    unsafe {
        let win = dib::pin_from(hwnd)?;
        // 若正处于滚轮缩放的最近邻预览帧，先精修，避免把低质量预览像素带进编辑（审查 P3）
        win.finalize_preview();
        let (x, y, _, _) = win.content_screen_rect();
        let pm = win.export_content()?;
        let (w, h) = (pm.width(), pm.height());
        Some((x, y, w, h, pm))
    }
}

/// 读取贴图用于非破坏性二次标注：(x, y, w, h, 100% 原始分辨率无标注底图, 已有矢量标注列表)。
/// 无论贴图当前是否缩放或开启色彩滤镜，均始终导出 100% 原始分辨率的 `clean_raw` 避免永久降采样。
pub fn read_for_edit_with_doc(hwnd: HWND) -> Option<(i32, i32, u32, u32, Pixmap, Vec<crate::editor::Object>)> {
    unsafe {
        let win = dib::pin_from(hwnd)?;
        win.finalize_preview();
        let (x, y, _, _) = win.content_screen_rect();
        if win.annotations.is_empty() && !win.geo_ops.is_empty() {
            // 无既有标注但做过旋转/翻转时，按当前朝向无损展开 100% 干净底图供正向标注
            let transformed = edit::apply_geo_ops_to(&win.clean_raw, &win.geo_ops);
            let clean = scale::unpremultiply_pixmap(&transformed)?;
            win.edit_baked_geo = true;
            let (w, h) = (clean.width(), clean.height());
            Some((x, y, w, h, clean, Vec::new()))
        } else {
            win.edit_baked_geo = false;
            let clean = win.export_clean_content()?;
            let (w, h) = (clean.width(), clean.height());
            Some((x, y, w, h, clean, win.annotations.clone()))
        }
    }
}

/// 读取超长贴图当前的 1:1 原始像素垂直阅读偏移（切入编辑时直接对齐到用户当前所看位置）。
pub fn is_private(hwnd: HWND) -> bool {
    unsafe { dib::pin_from(hwnd) }.is_some_and(|p| p.private)
}

pub fn read_edit_scroll_offset(hwnd: HWND) -> (i32, i32) {
    unsafe {
        let Some(win) = dib::pin_from(hwnd) else {
            return (0, 0);
        };
        if !win.geo_ops.is_empty() || win.scroll.max_scroll_y <= 0 {
            return (0, 0);
        }
        let s = win.scale().max(0.05);
        let orig_y = ((win.scroll.scroll_y as f32 / s).round() as i32 - win.pad as i32).max(0);
        (0, orig_y)
    }
}

/// 隐藏 / 恢复显示贴图（编辑期间隐藏）。
pub fn hide(hwnd: HWND) {
    unsafe {
        if let Some(win) = dib::pin_from(hwnd) {
            win.set_visible(false);
        }
    }
}

/// 恢复显示贴图（取消 / 复制 / 保存后）。
pub fn show(hwnd: HWND) {
    unsafe {
        if let Some(win) = dib::pin_from(hwnd) {
            win.edit_baked_geo = false;
            win.set_visible(true);
        }
    }
}

/// 编辑完成：用新内容替换贴图并恢复显示。
pub fn apply_edit(hwnd: HWND, pixmap: Pixmap) {
    unsafe {
        if let Some(win) = dib::pin_from(hwnd) {
            let _ = win.replace_content(pixmap);
            win.set_visible(true);
        }
    }
}

/// 非破坏性标注编辑完成：保留干净底图与矢量标注对象，经 `crate::render::bake_objects` 渲染并恢复显示。
pub fn apply_edit_with_doc(hwnd: HWND, base: Pixmap, objects: Vec<crate::editor::Object>) {
    unsafe {
        if let Some(win) = dib::pin_from(hwnd) {
            if let Err(error) = win.replace_content_with_doc(base, objects) {
                win.show_toast(format!("编辑未应用。{error}"));
            }
            win.set_visible(true);
        }
    }
}

/// 导出贴图内容像素（右键「另存为」用）：去边框扩展、premultiplied → straight。
pub fn export_content(hwnd: HWND) -> Option<Pixmap> {
    unsafe {
        let win = dib::pin_from(hwnd)?;
        win.finalize_preview();
        win.export_content()
    }
}

pub use payload::*;

/// 关闭全部贴图（含实时窗口贴图）。
pub fn close_all() {
    for h in pins().clone() {
        let _ = unsafe {
            PostMessageW(
                Some(HWND(h as *mut _)),
                WM_CLOSE,
                Default::default(),
                Default::default(),
            )
        };
    }
    live::close_all();
}

/// 切换全部贴图的边框显示（贴图窗口内快捷键 → 主窗口消息触发），返回切换后的状态；无贴图时返回 None。
pub fn toggle_border() -> Option<bool> {
    let hwnds = pins().clone();
    if hwnds.is_empty() {
        return None;
    }
    // 以第一张的当前状态决定目标方向：开 → 关 / 关 → 开
    let on = !unsafe { dib::pin_from(HWND(hwnds[0] as *mut _)) }
        .map(|w| w.show_border)
        .unwrap_or(false);
    for h in hwnds {
        unsafe {
            if let Some(w) = dib::pin_from(HWND(h as *mut _)) {
                w.toggle_border(on);
            }
        }
    }
    Some(on)
}

/// 两张可见贴图直接比较，更多贴图时明确选择目标。
pub(super) fn compare_with_other(hwnd: HWND, hinstance: HINSTANCE) -> Result<(), String> {
    let Some(other) = compare::choose_other(hwnd)? else {
        return Ok(());
    };
    if !pins().contains(&(other.0 as usize)) {
        return Err("目标贴图已关闭".into());
    }
    let a = export_content(hwnd).ok_or("无法读取当前贴图像素")?;
    let b = export_content(other).ok_or("无法读取目标贴图像素")?;
    let private = is_private(hwnd) || is_private(other);
    compare::open_compare(a, b, hinstance, private).map(|_| ())
}

#[cfg(test)]
mod clipboard_dedup_tests {
    use super::*;

    #[test]
    fn repeated_clipboard_pin_debounces_fast_double_tap_and_cascades_alive_duplicates() {
        let t0 = Instant::now();
        let work = (0, 0, 1920, 1040);
        let size = (400, 300);

        // 首次贴图：正常定位
        assert_eq!(
            decide_clipboard_pin(None, 42, t0, false, size, work),
            DuplicateDecision::Normal
        );

        let tracker = ClipboardPinTracker {
            last_seq: 42,
            last_time: t0,
            same_seq_count: 0,
            last_origin: (760, 370),
            alive_hwnds: vec![1],
        };

        // 200ms 内同序号连按：触发 350ms 防抖
        assert_eq!(
            decide_clipboard_pin(Some(&tracker), 42, t0 + Duration::from_millis(200), true, size, work),
            DuplicateDecision::Debounce
        );

        // >= 350ms 后同序号且旧贴图存活：按 (+28, +28) 级联错开
        assert_eq!(
            decide_clipboard_pin(Some(&tracker), 42, t0 + Duration::from_millis(400), true, size, work),
            DuplicateDecision::Cascade {
                origin: (788, 398),
                step: 1,
            }
        );

        // 若该序号的旧贴图都已关闭：恢复正常落点
        assert_eq!(
            decide_clipboard_pin(Some(&tracker), 42, t0 + Duration::from_millis(400), false, size, work),
            DuplicateDecision::Normal
        );

        // 剪贴板序号变化（复制了新内容）：即使在 100ms 内也不防抖，恢复正常落点
        assert_eq!(
            decide_clipboard_pin(Some(&tracker), 43, t0 + Duration::from_millis(100), true, size, work),
            DuplicateDecision::Normal
        );
    }

    #[test]
    fn duplicate_cascade_wraps_cleanly_inside_monitor_work_area() {
        let work = (0, 0, 1920, 1040);
        let size = (400, 300);
        // 临近工作区右下角再加 (+28, +28) 会越界，应折返回工作区顶部安全区
        let wrapped = compute_cascade_origin((1500, 725), 5, size, work);
        assert!(
            wrapped.0 >= 8 && wrapped.0 + size.0 <= 1920 - 8,
            "x 应在工作区内：{wrapped:?}"
        );
        assert_eq!(wrapped.1, 8, "越过下边界时应折返到工作区顶部留白处");
    }

    #[test]
    fn hglobal_payload_roundtrips_image_only_and_vector_objects() {
        let mut pm = Pixmap::new(16, 12).unwrap();
        pm.fill(tiny_skia::Color::from_rgba8(245, 244, 240, 255));
        let rect = crate::editor::Object {
            kind: crate::editor::Kind::Rect {
                a: crate::editor::Point::new(2.0, 2.0),
                b: crate::editor::Point::new(14.0, 10.0),
                radius: 0.0,
                filled: true,
            },
            style: crate::editor::Style::new([217, 119, 87, 255], 2.0),
        };

        // 图像旧格式 HGLOBAL 往返
        let hg_raw = encode_payload(&pm, (120, 240)).expect("纯图像载荷分配应成功");
        let (raw_pm, raw_pos) = unsafe { decode_payload(hg_raw) }.expect("纯图像载荷解码应成功");
        assert_eq!(raw_pos, (120, 240));
        assert_eq!(raw_pm.data(), pm.data());

        // v2 矢量标注 HGLOBAL 往返
        let hg_vec =
            encode_payload_with_objects(&pm, (-30, 88), std::slice::from_ref(&rect)).expect("矢量载荷分配应成功");
        let decoded = unsafe { decode_payload_full(hg_vec) }.expect("矢量载荷解码应成功");
        assert_eq!(decoded.pos, (-30, 88));
        assert_eq!(decoded.pixmap.data(), pm.data());
        assert_eq!(decoded.objects, vec![rect.clone()]);

        // decode_payload 读取 v2 矢量载荷时自动烘焙为可见像素，保证旧调用方无回归
        let hg_compat = encode_payload_with_objects(&pm, (10, 20), &[rect]).expect("兼容载荷分配应成功");
        let (baked_pm, compat_pos) = unsafe { decode_payload(hg_compat) }.expect("兼容解码应成功");
        assert_eq!(compat_pos, (10, 20));
        let mid = (6 * 16 + 8) * 4;
        assert_eq!(&baked_pm.data()[mid..mid + 4], &[217, 119, 87, 255]);
    }

    #[test]
    fn capture_exclusion_requires_confirmed_display_affinity() {
        // 已取消临时放行。隐藏必须由系统回读确认，共享时才可显示成功提示。
        let exclude = windows::Win32::UI::WindowsAndMessaging::WDA_EXCLUDEFROMCAPTURE.0;
        assert!(window::verify_display_affinity(true, true, true, exclude));
        assert!(!window::verify_display_affinity(true, true, true, 0));
        assert!(!window::verify_display_affinity(true, false, true, exclude));
        assert!(!window::verify_display_affinity(true, true, false, exclude));
        assert!(window::verify_display_affinity(false, true, true, 0));
    }

    #[test]
    fn shake_detector_triggers_only_on_rapid_reversals_with_cooldown() {
        // 1. 慢速单向拖拽绝不触发
        let mut det = ShakeDetector::default();
        for i in 0..20 {
            assert!(!det.feed(100 + i * 20, i as u64 * 40), "单向拖拽不应触发");
        }

        // 2. 单次折返（U 型拖回）绝不触发
        let mut det = ShakeDetector::default();
        assert!(!det.feed(100, 0));
        assert!(!det.feed(200, 50));
        assert!(!det.feed(100, 120));
        assert!(!det.feed(50, 180));

        // 3. 小幅手抖（单程 < 24px）绝不触发
        let mut det = ShakeDetector::default();
        assert!(!det.feed(100, 0));
        assert!(!det.feed(120, 40));
        assert!(!det.feed(102, 80));
        assert!(!det.feed(122, 120));
        assert!(!det.feed(104, 160));
        assert!(!det.feed(123, 200));

        // 4. 650ms 内完成 3 次 >= 24px 快速换向立即触发，并在 900ms 冷却期内防重复触发
        let mut det = ShakeDetector::default();
        assert!(!det.feed(100, 0));
        assert!(!det.feed(130, 50)); // 建立向右段 (+30px)
        assert!(!det.feed(100, 150)); // 第 1 次换向 (-30px)
        assert!(!det.feed(132, 260)); // 第 2 次换向 (+32px)
        assert!(det.feed(100, 360), "650ms 内第 3 次换向应立即触发摇晃");

        // 冷却期（360..1260ms）内继续剧烈摇晃不得二次触发
        assert!(!det.feed(140, 450));
        assert!(!det.feed(90, 550));
        assert!(!det.feed(140, 650));
        assert!(!det.feed(90, 750));
        assert!(!det.feed(140, 850));
        assert!(!det.feed(90, 1200));

        // 冷却期过后（>= 1260ms）再次快速摇晃可重新触发恢复
        assert!(!det.feed(100, 1300));
        assert!(!det.feed(130, 1360));
        assert!(!det.feed(100, 1440));
        assert!(!det.feed(130, 1520));
        assert!(det.feed(100, 1600), "冷却结束后应允许再次摇晃恢复");

        // 5. 超出 650ms 时间窗的旧换向会自动过期重置，不会误累积触发
        let mut det = ShakeDetector::default();
        assert!(!det.feed(100, 0));
        assert!(!det.feed(140, 50));
        assert!(!det.feed(100, 100)); // 第 1 次换向 (t=100)
        assert!(!det.feed(140, 450)); // 第 2 次换向 (t=450)
        assert!(!det.feed(100, 800), "t=100 的换向已超过 650ms 应过期，剩余 2 次不触发");
        assert!(det.feed(140, 950), "t=450/800/950 落在 650ms 窗内，3 次换向触发");
    }

    #[test]
    fn closed_pin_restore_skips_corrupt_entries_until_valid_pin_or_empty() {
        let dir = std::env::temp_dir().join(format!("loupe-closed-skip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // 栈底放 1 张完好 PNG，上方压入 2 条损坏/缺失记录
        let valid_path = dir.join("valid.png");
        let mut valid_pm = Pixmap::new(16, 12).unwrap();
        valid_pm.fill(tiny_skia::Color::from_rgba8(217, 119, 87, 255));
        crate::output::save_png(&valid_pm, &valid_path).unwrap();

        let corrupt_path = dir.join("corrupt.png");
        std::fs::write(&corrupt_path, b"not-a-png-header").unwrap();
        let missing_path = dir.join("missing.png");

        let stack = std::cell::RefCell::new(vec![
            history::ClosedPin {
                path: valid_path.clone(),
                x: 180,
                y: 220,
            },
            history::ClosedPin {
                path: corrupt_path.clone(),
                x: 50,
                y: 60,
            },
            history::ClosedPin {
                path: missing_path.clone(),
                x: 10,
                y: 20,
            },
        ]);

        let outcome = pop_next_valid_closed_pin(
            || stack.borrow().last().cloned(),
            anim::decode_png_file,
            |p, _| {
                stack.borrow_mut().retain(|item| item.path != p);
                Ok(())
            },
            |pm, pos| Ok((pm.width(), pm.height(), pos)),
        );
        assert_eq!(outcome.restored, Some((16, 12, (180, 220))));
        assert_eq!(
            outcome.skipped_corrupt, 2,
            "应跳过缺失与损坏的 2 条坏项并恢复下方有效贴图"
        );
        assert!(stack.borrow().is_empty(), "坏项与已恢复项都应从栈中移除");

        // 全为坏项时返回 None 且清空坏项，不卡死
        let broken_only = std::cell::RefCell::new(vec![
            history::ClosedPin {
                path: corrupt_path.clone(),
                x: 1,
                y: 2,
            },
            history::ClosedPin {
                path: missing_path,
                x: 3,
                y: 4,
            },
        ]);
        let empty_outcome = pop_next_valid_closed_pin(
            || broken_only.borrow().last().cloned(),
            anim::decode_png_file,
            |p, _| {
                broken_only.borrow_mut().retain(|item| item.path != p);
                Ok(())
            },
            |_, _| Ok(()),
        );
        assert_eq!(empty_outcome.restored, None);
        assert_eq!(empty_outcome.skipped_corrupt, 2);
        assert!(broken_only.borrow().is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tidy_restore_clamps_disconnected_monitor_coords_and_counts_successful_moves() {
        let primary_work = (0, 0, 1920, 1040);

        // 1. 纯钳制函数：右副屏/左副屏断开后坐标应钳入主屏工作区，有效坐标保持原样
        assert_eq!(
            clamp_window_origin_to_work_area(2400, 180, 400, 300, primary_work),
            (1520, 180)
        );
        assert_eq!(
            clamp_window_origin_to_work_area(-1400, -200, 400, 300, primary_work),
            (0, 0)
        );
        assert_eq!(
            clamp_window_origin_to_work_area(520, 310, 400, 300, primary_work),
            (520, 310)
        );
        assert_eq!(
            clamp_window_origin_to_work_area(100, 100, 2400, 1500, primary_work),
            (0, 0)
        );

        // 2. 完整还原流程：统计实际 SetWindowPos 成功数量并验证每个目标位置都在可见工作区内
        let saved = vec![
            (101isize, 2600, 120),  // 曾位于已断开的右侧副屏
            (202isize, -1200, 900), // 曾位于已断开的左侧副屏
            (303isize, 400, 300),   // 模拟已关闭或锁定的窗口（window_size 返回 None）
            (404isize, 600, 200),   // 模拟 SetWindowPos 失败
        ];
        let mut moved_to = Vec::new();
        let count = apply_tidy_restore(
            &saved,
            |h| match h {
                101 => Some((320, 240)),
                202 => Some((300, 220)),
                404 => Some((200, 150)),
                _ => None,
            },
            |_, _| primary_work,
            |h, nx, ny| {
                if h == 404 {
                    return false;
                }
                moved_to.push((h, nx, ny));
                true
            },
        );

        assert_eq!(count, 2, "仅统计实际移动成功的窗口数量");
        assert_eq!(moved_to, vec![(101, 1600, 120), (202, 0, 820)]);
    }
}
