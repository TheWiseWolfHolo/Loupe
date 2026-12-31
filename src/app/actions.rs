// SPDX-License-Identifier: GPL-3.0-only
//! `App` 消息处理器：截图、长截图后处理、自定义区域、
//! 延时视觉倒计时、前景窗口置顶、设置面板与配置应用。
//! 从 `mod.rs` 拆出，控制单文件规模；入口 `run` 与窗口过程见 `super` 与 `super::wndproc`。

mod edit_session;
pub(super) use edit_session::edit_layout;
use edit_session::run_standalone_pixmap_edit;
use std::sync::atomic::Ordering;

use tiny_skia::Pixmap;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, POINT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::UnregisterHotKey;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::settings::{Config, DoubleClickAction};

use super::custom_shot::{CaptureMode, CustomShotChoice};
use super::{
    App, ID_HOTKEY_PIN, OVERLAY_RUNNING, TIMER_OCR_IDLE, WM_OVERLAY_DONE, countdown, custom_shot, message_box,
};

enum AreaTarget {
    Pin,
    Edit,
    Copy(bool),
    Text,
}

impl App {
    pub fn start_capture(&self) {
        self.start_capture_mode_ex(false, None);
    }

    /// 托盘左键「截图并贴图」模式：进入截图覆盖层，且选区双击默认直接贴图。
    pub fn start_capture_and_pin(&self) {
        self.start_capture_mode_ex(false, Some(DoubleClickAction::Pin));
    }

    pub fn start_record(&self) {
        self.start_capture_mode_ex(true, None);
    }

    fn start_capture_mode_ex(&self, pick_record: bool, double_click_override: Option<DoubleClickAction>) {
        // 互斥：覆盖层已在运行时不再进入（F1 连按与鼠标截图键都会走到这里，
        // 重入等于再抓一份全屏位图、再弹一个覆盖层）
        if OVERLAY_RUNNING.swap(true, Ordering::AcqRel) {
            return;
        }
        countdown::cancel_active();
        // 在覆盖层/长截图抢占前台焦点之前快照真实目标窗口进程与标题，供 $process$/$title$ 使用
        let _ = crate::output::quick::capture_foreground_snapshot();
        crate::perf::mark_capture_start();
        let hinstance = self.hinstance.0 as usize;
        let main_hwnd = self.hwnd.0 as usize; // HWND 非 Send，跨线程传原生值
        let cfg_snap = self.config.clone();
        crate::output::set_default_jpeg_quality(cfg_snap.jpeg_quality);
        crate::output::clipboard::set_copy_logical_scale(cfg_snap.copy_logical_scale);
        // 截图期间撤销贴图全局热键：避免与覆盖层内快捷键双重触发。
        let _ = unsafe { UnregisterHotKey(Some(self.hwnd), ID_HOTKEY_PIN) };
        let mut opts = build_overlay_opts(&cfg_snap, double_click_override, None, pick_record);
        let longshot_save = opts.save.clone();
        let ui_scale = opts.ui_scale;
        let palette = opts.palette;
        std::thread::spawn(move || {
            let hinstance = HINSTANCE(hinstance as *mut _);
            let main_hwnd = HWND(main_hwnd as *mut _);
            opts.protected_windows = crate::capture::protected::snapshot_protected_windows();
            match crate::capture::capture_virtual_screen() {
                Ok(screen) => {
                    let result = crate::overlay::run(screen, opts, hinstance, main_hwnd);
                    match result {
                        // 使用 run_with_options 承接全部 6 种长截图后动作并应用自动裁剪/去边距持久化配置
                        crate::overlay::OverlayResult::Viewport((x, y, w, h)) => {
                            let longshot_opts = crate::longshot::LongshotOptions {
                                max_height: cfg_snap.longshot_max_height,
                                auto_crop: crate::longshot::effective_auto_crop(cfg_snap.longshot_auto_crop),
                                trim_margin: cfg_snap.longshot_trim_margin,
                            };
                            if let Some(res) = crate::longshot::run_with_options(
                                x,
                                y,
                                w,
                                h,
                                hinstance,
                                longshot_opts,
                                palette,
                                ui_scale,
                                longshot_save.clone(),
                            ) {
                                handle_longshot_result(
                                    res,
                                    (x, y, w, h),
                                    &cfg_snap,
                                    longshot_save,
                                    hinstance,
                                    main_hwnd,
                                );
                            }
                        }
                        // 本地原生录屏（GIF / WebP / MP4 + 鼠标标注）
                        crate::overlay::OverlayResult::Record((x, y, w, h)) => {
                            let main = main_hwnd.0 as usize;
                            crate::record::run_with_prefs(
                                x,
                                y,
                                w,
                                h,
                                hinstance,
                                palette,
                                ui_scale,
                                longshot_save,
                                cfg_snap.record,
                                move |prefs| {
                                    *super::RECORD_PREFS_CHANGED.lock().unwrap() = Some(prefs);
                                    unsafe {
                                        let _ = PostMessageW(
                                            Some(HWND(main as *mut _)),
                                            super::WM_RECORD_PREFS_CHANGED,
                                            WPARAM(0),
                                            LPARAM(0),
                                        );
                                    }
                                },
                            );
                        }
                        crate::overlay::OverlayResult::Done | crate::overlay::OverlayResult::Cancelled => {}
                    }
                }
                Err(e) => message_box(None, &format!("抓屏失败：{e}"), MB_OK | MB_ICONERROR),
            }
            OVERLAY_RUNNING.store(false, Ordering::Release);
            // 通知主线程重注册贴图热键（截图已结束）
            let _ = unsafe { PostMessageW(Some(main_hwnd), WM_OVERLAY_DONE, WPARAM(0), LPARAM(0)) };
        });
    }

    /// 打开自定义区域与预设尺寸快捷截图浮窗。
    pub fn open_custom_shot(&self) {
        let palette = crate::theme::palette(crate::theme::resolve(self.config.theme));
        let Some(choice) = custom_shot::popup(self.hwnd, palette) else {
            return;
        };
        match choice {
            CustomShotChoice::DelaySecs(secs) => self.start_delayed_capture(secs),
            CustomShotChoice::Region { w, h, mode } => self.capture_preset_region(w, h, mode),
        }
    }

    /// 截取光标所在显示器中央的固定尺寸区域，并按所选模式复制 / 贴图 / 进入编辑。
    fn capture_preset_region(&self, req_w: u32, req_h: u32, mode: CaptureMode) {
        let monitor = custom_shot::cursor_monitor_rect();
        let (x, y, _, _, w, h) = unsafe {
            custom_shot::centered_crop_rect(
                monitor,
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1) as u32,
                GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1) as u32,
                req_w,
                req_h,
            )
        };
        let _ = crate::output::quick::capture_foreground_snapshot();
        crate::output::set_default_jpeg_quality(self.config.jpeg_quality);
        crate::output::clipboard::set_copy_logical_scale(self.config.copy_logical_scale);
        let target = match mode {
            CaptureMode::Copy => AreaTarget::Copy(true),
            CaptureMode::Pin => AreaTarget::Pin,
            CaptureMode::Edit => AreaTarget::Edit,
        };
        self.capture_area((x, y, w, h), target);
    }

    /// 从原始分辨率打开独立编辑窗口。
    pub fn start_pixmap_edit(&self, pixmap: Pixmap, anchor_pos: Option<(i32, i32)>) {
        self.edit_image(Some((pixmap, anchor_pos)));
    }

    pub(super) fn edit_image(&self, source: Option<(Pixmap, Option<(i32, i32)>)>) {
        if OVERLAY_RUNNING.swap(true, Ordering::AcqRel) {
            return;
        }
        let hinstance = self.hinstance.0 as usize;
        let main_hwnd = self.hwnd.0 as usize;
        let cfg_snap = self.config.clone();
        let _ = unsafe { UnregisterHotKey(Some(self.hwnd), ID_HOTKEY_PIN) };
        std::thread::spawn(move || {
            let hinstance = HINSTANCE(hinstance as *mut _);
            let main_hwnd = HWND(main_hwnd as *mut _);
            let document = match source {
                Some((pm, anchor)) => Ok((pm, Vec::new(), anchor)),
                None => crate::output::history::resume().map(|(pm, edit)| (pm, edit.objects, Some(edit.origin))),
            };
            match document {
                Ok((pm, objects, pos)) => run_standalone_pixmap_edit(pm, objects, pos, &cfg_snap, hinstance, main_hwnd),
                Err(e) => message_box(None, &e, MB_OK | MB_ICONERROR),
            }
            OVERLAY_RUNNING.store(false, Ordering::Release);
            let _ = unsafe { PostMessageW(Some(main_hwnd), WM_OVERLAY_DONE, WPARAM(0), LPARAM(0)) };
        });
    }

    /// 切换当前前景（或光标下）顶层窗口的置顶状态，排除桌面、任务栏与本程序。
    pub fn toggle_foreground_topmost(&self) {
        let Some(root) = target_external_root_window() else {
            return;
        };
        let ex_style = unsafe { GetWindowLongPtrW(root, GWL_EXSTYLE) as u32 };
        let was_topmost = (ex_style & WS_EX_TOPMOST.0) != 0;
        let insert_after = if was_topmost { HWND_NOTOPMOST } else { HWND_TOPMOST };
        let ok = unsafe {
            SetWindowPos(
                root,
                Some(insert_after),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
            .is_ok()
        };
        if ok {
            let title = window_title_or_default(root);
            if was_topmost {
                self.balloon("窗口置顶", &format!("已取消置顶：{title}"));
            } else {
                self.balloon("窗口置顶", &format!("已置顶：{title}"));
            }
        }
    }

    /// 窗口实时贴图走 DWM 实时缩略图投影，支持多窗口并存。
    pub fn pin_active_window(&self) {
        if let Err(e) = crate::pin::pin_window_under_cursor(self.hinstance) {
            self.balloon("窗口实时贴图", &e);
        }
    }

    /// 零注入直贴前景资源管理器中选中的文件与文件夹（最多 5 项，供全局热键调用）。
    pub fn pin_explorer_selection(&self) {
        self.pin_explorer_paths(super::explorer_sel::selected_paths());
    }

    /// 从托盘菜单触发的资源管理器直贴：因托盘/弹出菜单会抢走前景焦点，允许回退到 Z 序最靠前的可见资源管理器窗口。
    pub fn pin_explorer_selection_from_tray(&self) {
        self.pin_explorer_paths(super::explorer_sel::selected_paths_with_fallback(true));
    }

    fn pin_explorer_paths(&self, paths: Vec<std::path::PathBuf>) {
        if paths.is_empty() {
            let palette = crate::theme::palette(crate::theme::resolve(self.config.theme));
            super::cloud_pill::show_notice(
                self.hwnd,
                "请先在资源管理器中选中文件或文件夹",
                super::cloud_pill::NoticeTone::Neutral,
                1_800,
                palette,
            );
            return;
        }
        let pinned = crate::pin::pin_paths(&paths, self.hinstance, self.config.pin_position, self.config.pin_border);
        if pinned > 0 {
            self.arm_ocr_idle_timer();
        }
    }

    /// 从剪贴板文本生成离线二维码并贴到桌面（纯本地生成，零联网）。
    pub fn qr_pin_from_clipboard(&self) {
        let Some(raw) = crate::output::read_text_from_clipboard() else {
            self.balloon("二维码贴图", "剪贴板中没有文本内容");
            return;
        };
        let text = raw.trim();
        if text.is_empty() {
            self.balloon("二维码贴图", "剪贴板文本为空");
            return;
        }
        match crate::pin::create_qr_pin(
            text,
            self.hinstance,
            crate::settings::PinPosition::Center,
            self.config.pin_border,
        ) {
            Ok(_) => self.arm_ocr_idle_timer(),
            Err(e) => self.balloon("二维码生成失败", &e),
        }
    }

    /// 退出前保存尚未关闭的贴图会话到 `%APPDATA%\loupe\pins\`。
    pub fn save_pin_session(&self) {
        if !self.config.restore_pins_on_startup {
            return;
        }
        crate::pin::save_session();
    }

    /// 启动时恢复上次未关闭的贴图会话。
    pub fn restore_pin_session(&self) {
        if !self.config.restore_pins_on_startup {
            return;
        }
        if crate::pin::restore_session(self.hinstance, self.config.pin_border) > 0 {
            self.arm_ocr_idle_timer();
        }
    }

    #[allow(dead_code)]
    pub fn not_yet(&self, feature: &str, milestone: &str) {
        let text = format!("{feature}尚未实现（{milestone}）。");
        message_box(Some(self.hwnd), &text, MB_OK | MB_ICONINFORMATION);
    }

    /// 打开设置面板：主线程模态运行，防重入。
    /// 已打开时（面板最小化或只是被其他窗口遮住，再点托盘）不重开，只把它还原并置前。
    pub fn open_settings(&mut self) {
        if self.settings_open {
            crate::settings::panel::focus_existing();
            return;
        }
        self.config.cloud_ocr.engine = crate::translate::cloud_ocr_engine();
        self.config.tuning = crate::settings::tuning::get();
        if let Some(auto_crop) = crate::longshot::runtime_auto_crop() {
            self.config.longshot_auto_crop = auto_crop;
        }
        self.settings_open = true;
        crate::settings::panel::run(self);
        self.settings_open = false;
        self.sync_pin_theme();
    }

    /// 同步当前已解析的主题到贴图模块（右键菜单、色卡与便签卡共用）。
    pub fn sync_pin_theme(&self) {
        crate::pin::set_theme(crate::theme::resolve(self.config.theme));
    }

    /// 启动带悬浮视觉倒计时胶囊的延时截图（秒级，支持点击或按 Esc 取消）。
    pub fn start_delayed_capture(&self, secs: u32) {
        let palette = crate::theme::palette(crate::theme::resolve(self.config.theme));
        countdown::start(self.hwnd, secs, palette);
    }

    /// 安排一次延时截图（毫秒入口，自动转发到可视化倒计时胶囊）。
    #[allow(dead_code)]
    pub fn schedule_delayed_capture(&self, delay_ms: u32) {
        self.start_delayed_capture(delay_ms.div_ceil(1_000));
    }

    /// 重置一次性 2 分钟空闲定时器，用于到期卸载空闲的进程内后备 OCR 会话（待机 0 轮询）。
    pub fn arm_ocr_idle_timer(&self) {
        unsafe {
            let _ = SetTimer(Some(self.hwnd), TIMER_OCR_IDLE, 120_000, None);
        }
    }

    pub fn global_shot(&self, action: super::gmouse::Action, area: (i32, i32, u32, u32)) {
        use super::gmouse::Action;
        let target = match action {
            Action::Copy => AreaTarget::Copy(false),
            Action::CopyText => AreaTarget::Text,
            Action::Pin => AreaTarget::Pin,
        };
        self.capture_area(area, target);
    }

    /// 预设尺寸和全局鼠标拖选共用同一条区域采集路径，不分配整屏画布。
    fn capture_area(&self, (x, y, w, h): (i32, i32, u32, u32), target: AreaTarget) {
        use super::delivery::{Delivery, post};
        let hwnd = self.hwnd.0 as usize;
        let logical = self.config.copy_logical_scale;
        let ticket = matches!(target, AreaTarget::Copy(_) | AreaTarget::Text)
            .then(|| crate::output::clipboard::CopyTicket::begin(false));
        std::thread::spawn(move || {
            let work = || -> Result<(), String> {
                let main = HWND(hwnd as *mut _);
                let shot = crate::capture::capture_desktop_region(x, y, w, h)?;
                let size = tiny_skia::IntSize::from_wh(w, h).ok_or("截图尺寸非法")?;
                let pm = Pixmap::from_vec(shot.rgba, size).ok_or("截图像素长度不符")?;
                match target {
                    AreaTarget::Pin | AreaTarget::Edit => post(
                        main,
                        Delivery::Area {
                            pixels: pm,
                            origin: (x, y),
                            edit: matches!(target, AreaTarget::Edit),
                        },
                    )?,
                    AreaTarget::Copy(notify) => {
                        let scale = crate::output::clipboard::scale_for_rect(x, y, w, h, logical);
                        let scaled = crate::output::clipboard::maybe_downsample_logical_scale(&pm, scale, logical);
                        ticket.ok_or("复制请求已失效")?.image(&scaled, Some((x, y)))?;
                        if notify {
                            post(main, Delivery::Copied(w, h))?;
                        }
                    }
                    AreaTarget::Text => {
                        let cancel = rapidocr_core::OcrCancellationToken::new();
                        match crate::ocr::recognize_text(&pm, &cancel) {
                            crate::ocr::OcrOutcome::Ready(doc) => {
                                let text = crate::ocr::layout::extract_text(&doc, None, true);
                                if text.trim().is_empty() {
                                    message_box(None, "这块区域里没有识别到文字。", MB_OK | MB_ICONINFORMATION);
                                } else {
                                    ticket.ok_or("复制请求已失效")?.text(&text)?;
                                }
                            }
                            crate::ocr::OcrOutcome::MissingModels(dir) => {
                                return Err(format!("没有找到文字识别模型，{}", dir.display()));
                            }
                            crate::ocr::OcrOutcome::Failed(e) => return Err(e),
                        }
                    }
                }
                Ok(())
            };
            if let Err(e) = work() {
                message_box(None, &format!("区域截图失败。{e}"), MB_OK | MB_ICONERROR);
            }
        });
    }

    /// 应用设置面板的工作副本（保留面板未暴露的运行时记忆字段）。
    pub fn apply_panel_config(&mut self, cfg: &Config) {
        self.apply_config_inner(cfg, true);
    }

    /// 应用用户显式导入的完整配置（包含画笔色板、贴图边框、美化开关等全部字段，不静默回退旧值）。
    pub fn apply_imported_config(&mut self, cfg: &Config) {
        self.apply_config_inner(cfg, false);
    }

    fn apply_config_inner(&mut self, cfg: &Config, preserve_runtime_fields: bool) {
        if self.config.shot_history_max != cfg.shot_history_max {
            crate::output::history::invalidate_sessions();
        }
        // 普通设置面板同步保留未暴露的运行时记忆字段；显式导入配置时按用户导入文件完整生效。
        let last_save_ext = self.config.last_save_ext.clone();
        let last_save_dir = self.config.last_save_dir.clone();
        let swatch_colors = self.config.swatch_colors;
        let color_index = self.config.color_index;
        let line_style = self.config.line_style;
        let arrow_style = self.config.arrow_style;
        let glow_opacity = self.config.glow_opacity;
        let badge_mark = self.config.badge_mark;
        let beautify_enabled = self.config.beautify_enabled;
        let pin_border = self.config.pin_border;
        let hotkeys_changed =
            super::hotkey::global_hotkeys(&self.config.hotkey) != super::hotkey::global_hotkeys(&cfg.hotkey);
        let mouse_hotkey_changed = super::mouse::wanted(&self.config.hotkey) != super::mouse::wanted(&cfg.hotkey);
        self.config = cfg.clone();
        if preserve_runtime_fields {
            self.config.last_save_ext = last_save_ext;
            self.config.last_save_dir = last_save_dir;
            self.config.swatch_colors = swatch_colors;
            self.config.color_index = color_index;
            self.config.line_style = line_style;
            self.config.arrow_style = arrow_style;
            self.config.glow_opacity = glow_opacity;
            self.config.badge_mark = badge_mark;
            self.config.beautify_enabled = beautify_enabled;
            self.config.pin_border = pin_border;
        }
        if !self.config.auto_check_update {
            // 关闭自动检查更新时立刻撤销启动后 12 秒的一次性检查定时器，禁止关掉开关后仍联网。
            unsafe {
                let _ = KillTimer(Some(self.hwnd), super::TIMER_UPDATE_CHECK);
            }
        }
        self.config.save();
        if hotkeys_changed {
            self.register_hotkeys();
        }
        if hotkeys_changed || mouse_hotkey_changed {
            super::mouse::install(self.hwnd, super::mouse::wanted(&self.config.hotkey));
        }
        // 贴图内边框快捷键：立即下发给贴图窗口（含已存在的）
        crate::pin::set_border_key(cfg.hotkey.border_key, cfg.hotkey.border_modifiers);
        crate::pin::set_double_click_thumbnail(cfg.pin_double_click == crate::settings::PinDoubleClick::Thumbnail);
        crate::translate::set_config(&cfg.translate);
        crate::translate::set_cloud_ocr_config(&cfg.cloud_ocr);
        crate::settings::tuning::set(cfg.tuning);
        crate::output::set_default_jpeg_quality(cfg.jpeg_quality);
        crate::output::clipboard::set_copy_logical_scale(cfg.copy_logical_scale);
        crate::longshot::sync_auto_crop_from_config(cfg.longshot_auto_crop);
        super::gmouse::sync(self.hwnd, &self.config);
        super::history_search::refresh_theme(cfg.theme);
        self.sync_pin_theme();
    }

    /// 贴图边框开关（贴图窗口内快捷键 -> 本消息触发）：
    /// 切全部贴图的边框显示，并把新状态写入默认配置（后续新贴图跟随）。
    pub fn toggle_pin_border(&mut self) {
        let next = crate::pin::toggle_border();
        if let Some(next) = next {
            self.config.pin_border = next;
            self.config.save();
        }
    }

    /// 启动后静默检查更新：失败不打扰用户。
    pub fn check_update_silently(&mut self) {
        let skipped = self.config.skipped_version.clone();
        crate::update::check::check_in_background(skipped);
    }
}

/// 统一构建覆盖层启动参数，避免普通截图、录屏与独立图像标注之间字段漂移。
pub(super) fn build_overlay_opts(
    cfg: &Config,
    double_click_override: Option<DoubleClickAction>,
    pin_edit: Option<crate::overlay::PinEdit>,
    pick_record: bool,
) -> crate::overlay::OverlayOpts {
    let locked = pin_edit.is_some();
    crate::overlay::OverlayOpts {
        palette: crate::theme::palette(crate::theme::resolve(cfg.theme)),
        tool_keys: cfg.tool_keys.clone(),
        longshot_key: cfg.hotkey.longshot_key,
        fullscreen_key: cfg.hotkey.fullscreen_key,
        last_area_key: cfg.hotkey.last_area_key,
        save_key: cfg.hotkey.save_key,
        save_modifiers: cfg.hotkey.save_modifiers,
        quick_save_key: cfg.hotkey.quick_save_key,
        quick_save_modifiers: cfg.hotkey.quick_save_modifiers,
        quick_save: cfg.quick_save.clone(),
        visibility: cfg.toolbar.clone(),
        confirm_cancel: cfg.confirm_cancel,
        pin_key: cfg.hotkey.pin_key,
        pin_modifiers: cfg.hotkey.pin_modifiers,
        recapture_key: if locked {
            crate::settings::UNBOUND
        } else {
            cfg.hotkey.recapture_key
        },
        recapture_modifiers: if locked { 0 } else { cfg.hotkey.recapture_modifiers },
        double_click: double_click_override.unwrap_or(cfg.double_click_action),
        ocr_after_copy: if locked {
            crate::settings::OcrAfterCopy::Close
        } else {
            cfg.ocr_after_copy
        },
        beautify_enabled: cfg.beautify_enabled,
        window_snap: cfg.window_snap,
        control_snap: cfg.control_snap,
        colors: cfg.swatch_colors,
        color_index: cfg.color_index,
        line_style: cfg.line_style,
        arrow_style: cfg.arrow_style,
        glow_opacity: cfg.glow_opacity,
        badge_mark: cfg.badge_mark,
        save: crate::settings::SavePrefs {
            name_style: cfg.name_style,
            name_template: Some(cfg.quick_save.name_or_default()),
            last_ext: cfg.last_save_ext.clone(),
            last_dir: cfg.last_save_dir.clone(),
        },
        ui_scale: cfg.ui_scale,
        shot_history: crate::output::history::SessionHistory::new(if locked { 0 } else { cfg.shot_history_max }),
        pin_edit,
        pick_record,
        agent_pick: None,
        protected_windows: Vec::new(),
    }
}

/// 准备长截图快速保存配置：继承文件名模板并在超 JPEG 65000px 上限时自动降级为 PNG。
fn prepare_longshot_quick_save(
    cfg: &Config,
    save: &crate::settings::SavePrefs,
    w: u32,
    h: u32,
) -> (crate::settings::QuickSaveConfig, Option<String>) {
    let mut quick_cfg = cfg.quick_save.clone();
    if quick_cfg.name.is_none() && save.name_template.is_some() {
        quick_cfg.name = save.name_template.clone();
    }
    let notice = crate::longshot::guard_quick_save_format(&mut quick_cfg, w, h);
    (quick_cfg, notice)
}

/// 解析长截图另存/默认保存目标路径，并对超 JPEG 65000px 上限的 `.jpg`/`.jpeg` 路径做兜底降级。
fn resolve_longshot_save_path(
    save_as: Option<std::path::PathBuf>,
    w: u32,
    h: u32,
) -> (std::path::PathBuf, Option<String>) {
    let raw_path = match save_as {
        Some(path) => path,
        None => {
            let dir = crate::output::default_save_dir();
            let _ = std::fs::create_dir_all(&dir);
            dir.join(crate::output::timestamped_filename("png"))
        }
    };
    crate::longshot::guard_jpeg_save_path(raw_path, w, h)
}

/// 分发长截图 `run_with_options` 的 6 种后动作（复制 / 贴图 / 另存 / 快速保存 / 标注编辑 / 离线 OCR）。
fn handle_longshot_result(
    res: crate::longshot::LongshotResult,
    _initial_viewport: (i32, i32, u32, u32),
    cfg: &Config,
    save: crate::settings::SavePrefs,
    hinstance: HINSTANCE,
    main_hwnd: HWND,
) {
    use crate::longshot::FinishMode;
    let crate::longshot::LongshotResult {
        mode,
        pixmap,
        save_as,
        viewport,
    } = res;
    let origin = (viewport.0, viewport.1);
    let dpi_scale = crate::output::clipboard::scale_for_rect(
        viewport.0,
        viewport.1,
        viewport.2,
        viewport.3,
        cfg.copy_logical_scale,
    );
    let logical_scale = cfg.copy_logical_scale;
    let jpeg_quality = cfg.jpeg_quality;
    match mode {
        FinishMode::Edit => {
            run_standalone_pixmap_edit(pixmap, Vec::new(), Some(origin), cfg, hinstance, main_hwnd);
        }
        FinishMode::Ocr => {
            crate::longshot::finish_ocr(pixmap, origin, main_hwnd);
        }
        FinishMode::Pin => super::delivery::pin(main_hwnd, pixmap, origin, false),
        FinishMode::QuickSave => {
            let (quick_cfg, jpeg_notice) = prepare_longshot_quick_save(cfg, &save, pixmap.width(), pixmap.height());
            let ticket = crate::output::clipboard::CopyTicket::observe(false);
            std::thread::spawn(move || {
                let t = crate::output::quick::TimeParts::now();
                match crate::output::quick::save_quickly_with_options(&pixmap, &quick_cfg, &t, None, jpeg_quality) {
                    Ok(_) => {
                        if let Some(msg) = jpeg_notice {
                            message_box(None, &msg, MB_OK | MB_ICONINFORMATION);
                        }
                        if quick_cfg.also_copy {
                            let to_copy = crate::output::clipboard::maybe_downsample_logical_scale(
                                &pixmap,
                                dpi_scale,
                                logical_scale,
                            );
                            if let Err(e) = ticket.image(to_copy.as_ref(), Some(origin)) {
                                message_box(None, &format!("复制失败：{e}"), MB_OK | MB_ICONERROR);
                            }
                        }
                    }
                    Err(e) => message_box(None, &format!("快速保存失败：{e}"), MB_OK | MB_ICONERROR),
                }
            });
        }
        FinishMode::Copy | FinishMode::Save => {
            let ticket = crate::output::clipboard::CopyTicket::begin(false);
            std::thread::spawn(move || {
                let to_copy =
                    crate::output::clipboard::maybe_downsample_logical_scale(&pixmap, dpi_scale, logical_scale);
                if let Err(e) = ticket.image(to_copy.as_ref(), Some(origin)) {
                    message_box(None, &format!("复制失败：{e}"), MB_OK | MB_ICONERROR);
                }
                let (path, jpeg_notice) = resolve_longshot_save_path(save_as, pixmap.width(), pixmap.height());
                if let Err(e) = crate::output::save_file_with_quality(&pixmap, &path, jpeg_quality) {
                    message_box(None, &format!("保存失败：{e}"), MB_OK | MB_ICONERROR);
                } else if let Some(msg) = jpeg_notice {
                    message_box(None, &msg, MB_OK | MB_ICONINFORMATION);
                }
            });
        }
    }
}

/// 筛选前景（回退光标下）可操作的外部顶层窗口。
fn target_external_root_window() -> Option<HWND> {
    let fg = unsafe { GetForegroundWindow() };
    if let Some(root) = validate_external_root(fg) {
        return Some(root);
    }
    cursor_external_root_window()
}

fn cursor_external_root_window() -> Option<HWND> {
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
        let hit = WindowFromPoint(pt);
        validate_external_root(hit)
    }
}

fn validate_external_root(hwnd: HWND) -> Option<HWND> {
    if hwnd.0.is_null() {
        return None;
    }
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    let target = if root.0.is_null() { hwnd } else { root };
    if unsafe { !IsWindow(Some(target)).as_bool() || !IsWindowVisible(target).as_bool() } {
        return None;
    }
    let mut pid = 0u32;
    unsafe {
        let _ = GetWindowThreadProcessId(target, Some(&mut pid));
    }
    if pid == 0 || pid == std::process::id() {
        return None;
    }
    let class = window_class_name(target);
    if is_system_shell_class(&class) {
        return None;
    }
    Some(target)
}

fn window_class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..len])
}

fn window_title_or_default(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let len = unsafe { GetWindowTextW(hwnd, &mut buf) } as usize;
    let s = String::from_utf16_lossy(&buf[..len]);
    let trimmed = s.trim();
    if trimmed.is_empty() {
        "当前窗口".to_string()
    } else {
        trimmed.to_string()
    }
}

/// 桌面、任务栏等系统外壳窗口不参与置顶切换或窗口贴图。
pub(crate) fn is_system_shell_class(class: &str) -> bool {
    matches!(
        class,
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "Windows.UI.Core.CoreWindow"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_shell_classes_are_excluded_from_topmost_and_pin() {
        for cls in [
            "Progman",
            "WorkerW",
            "Shell_TrayWnd",
            "Shell_SecondaryTrayWnd",
            "Windows.UI.Core.CoreWindow",
        ] {
            assert!(is_system_shell_class(cls), "{cls} 应被排除");
        }
        assert!(!is_system_shell_class("Notepad"));
        assert!(!is_system_shell_class("Chrome_WidgetWin_1"));
    }

    #[test]
    fn longshot_quick_save_and_save_path_guard_oversized_jpeg() {
        let mut cfg = Config::default();
        cfg.quick_save.format = crate::settings::SaveFormat::Jpeg;
        cfg.quick_save.name = None;
        let prefs = crate::settings::SavePrefs {
            name_style: crate::settings::NameStyle::DateTime,
            name_template: Some("long_$yyyy$".into()),
            last_ext: Some("jpg".into()),
            last_dir: None,
        };

        // 未超限时保留 JPEG 与模板
        let (ok_cfg, ok_notice) = prepare_longshot_quick_save(&cfg, &prefs, 1200, 65_000);
        assert_eq!(ok_cfg.format, crate::settings::SaveFormat::Jpeg);
        assert_eq!(ok_cfg.name.as_deref(), Some("long_$yyyy$"));
        assert!(ok_notice.is_none());

        // 超 65000px 上限时快速保存自动降级 PNG 并附带提示
        let (png_cfg, notice) = prepare_longshot_quick_save(&cfg, &prefs, 1200, 65_001);
        assert_eq!(png_cfg.format, crate::settings::SaveFormat::Png);
        assert!(
            notice
                .as_deref()
                .is_some_and(|m| m.contains("65000px") && m.contains("PNG"))
        );

        // 另存路径同样对超限 .jpg 做纵深兜底降级为 .png
        let (guarded_path, path_notice) =
            resolve_longshot_save_path(Some(std::path::PathBuf::from(r"C:\shots\tall.jpg")), 1200, 70_000);
        assert_eq!(guarded_path, std::path::PathBuf::from(r"C:\shots\tall.png"));
        assert!(path_notice.as_deref().is_some_and(|m| m.contains("65000px")));

        let (normal_path, normal_notice) =
            resolve_longshot_save_path(Some(std::path::PathBuf::from(r"C:\shots\ok.jpg")), 1200, 65_000);
        assert_eq!(normal_path, std::path::PathBuf::from(r"C:\shots\ok.jpg"));
        assert!(normal_notice.is_none());
    }
}
