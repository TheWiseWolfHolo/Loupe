// SPDX-License-Identifier: GPL-3.0-only
//! 消息窗口与窗口过程：注册窗口类、创建隐藏窗口、分发消息。
//! 拆分自 `app`：`run` 入口与 `App` 状态在父模块，本文件只管窗口与消息路由。

use windows::Win32::Foundation::{GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HBRUSH;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use super::{
    App, TIMER_DELAYED_CAPTURE, TIMER_OCR_IDLE, TIMER_UPDATE_CHECK, WINDOW_CLASS, WM_COUNTDOWN_FIRE, WM_OVERLAY_DONE,
    WM_PIN_BORDER_CHANGED, WM_PIN_EDIT_REQUEST, WM_PIN_SAVE_REQUEST, WM_TRAY, icon_resource, tray,
};

/// 注册消息窗口类并创建窗口（隐藏）。
pub(super) fn create_message_window(hinstance: HINSTANCE) -> Result<HWND, String> {
    unsafe {
        let icon = LoadIconW(Some(hinstance), icon_resource()).unwrap_or_default();
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: hinstance,
            hIcon: icon,
            hCursor: Default::default(),
            hbrBackground: HBRUSH::default(),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: WINDOW_CLASS,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            return Err(format!("注册窗口类失败，错误码 {}", GetLastError().0));
        }

        let hwnd = match CreateWindowExW(
            WINDOW_EX_STYLE(0),
            WINDOW_CLASS,
            w!("Loupe"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance),
            None,
        ) {
            Ok(h) => h,
            Err(e) => return Err(format!("创建窗口失败：{e}")),
        };
        // 若用户以管理员身份启动 Loupe，放行普通权限 explorer 的托盘重建和点击消息。
        let taskbar_msg = tray::taskbar_created_message();
        if taskbar_msg != 0 {
            log_uipi_failure(
                "TaskbarCreated",
                ChangeWindowMessageFilterEx(hwnd, taskbar_msg, MSGFLT_ALLOW, None),
            );
        }
        log_uipi_failure(
            "WM_TRAY",
            ChangeWindowMessageFilterEx(hwnd, WM_TRAY, MSGFLT_ALLOW, None),
        );
        log_uipi_failure(
            "WM_COPYDATA",
            ChangeWindowMessageFilterEx(hwnd, WM_COPYDATA, MSGFLT_ALLOW, None),
        );
        log_uipi_failure(
            "WM_ACTIVATE",
            ChangeWindowMessageFilterEx(hwnd, super::WM_ACTIVATE, MSGFLT_ALLOW, None),
        );
        Ok(hwnd)
    }
}

/// UIPI 放行失败只在调试时提示：失败不致命，仅退化为「收不到 explorer 的低权限消息」。
fn log_uipi_failure(name: &str, result: windows::core::Result<()>) {
    if let Err(e) = result
        && std::env::var_os("LOUPE_DEBUG").is_some()
    {
        eprintln!("[loupe] UIPI 放行 {name} 失败：{e:?}");
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // explorer 启动/重启后任务栏通知区重建：重新添加托盘图标（开机自启早于 explorer 就绪时）。
    if tray::is_taskbar_created(msg) {
        if let Some(app) = app_from(hwnd) {
            app.restore_tray();
        }
        return LRESULT(0);
    }
    match msg {
        WM_TIMER if wparam.0 == tray::TIMER_TRAY_RETRY => {
            // 托盘图标补加重试：explorer 通知区就绪前 NIM_ADD 会失败。
            // 这里不能走 restore_tray：计数被清零会变成无限重试。
            if let Some(app) = app_from(hwnd) {
                app.ensure_tray();
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_UPDATE_CHECK => {
            // 启动后一次性检查更新：立刻停掉定时器，并再次复核开关防止启动后 12 秒内已关闭自动更新却仍联网。
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_UPDATE_CHECK);
            }
            if let Some(app) = app_from(hwnd)
                && app.config.auto_check_update
            {
                app.check_update_silently();
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_OCR_IDLE => {
            // 一次性空闲清理：立即停止定时器（零常驻轮询），并释放空闲的进程内后备 OCR 会话。
            // 定时器响的时候会话可能还没闲够（识别在计时开始之后才跑完），那就再等一轮，直到真的释放。
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_OCR_IDLE);
            }
            if crate::ocr::unload_idle_fallback(std::time::Duration::from_secs(120))
                && let Some(app) = app_from(hwnd)
            {
                app.arm_ocr_idle_timer();
            }
            LRESULT(0)
        }
        msg if msg == crate::ocr::WM_OCR_ARM_IDLE => {
            if let Some(app) = app_from(hwnd) {
                app.arm_ocr_idle_timer();
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_DELAYED_CAPTURE => {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_DELAYED_CAPTURE);
            }
            if let Some(app) = app_from(hwnd) {
                app.start_capture();
            }
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            if crate::theme::is_theme_change(lparam.0 as usize)
                && let Some(app) = app_from(hwnd)
            {
                app.sync_pin_theme();
                super::history_search::refresh_theme(app.config.theme);
            }
            LRESULT(0)
        }
        WM_POWERBROADCAST => {
            // 休眠唤醒后通知区可能重建：explorer 未重启时不会有 TaskbarCreated
            let event = wparam.0 as u32;
            if matches!(
                event,
                PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND | PBT_APMRESUMECRITICAL
            ) {
                if let Some(app) = app_from(hwnd) {
                    app.restore_tray();
                }
                LRESULT(1) // TRUE：已处理
            } else {
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
        super::WM_AGENT_REQUEST => {
            if let Some(app) = app_from(hwnd)
                && let Some(request) = crate::agent::pipe::take_request()
            {
                app.handle_agent_request(request);
            }
            LRESULT(0)
        }
        super::WM_AGENT_OCR_DONE => {
            if let Some(app) = app_from(hwnd) {
                app.arm_ocr_idle_timer();
            }
            LRESULT(0)
        }
        super::WM_RECORD_PREFS_CHANGED => {
            if let Some(app) = app_from(hwnd)
                && let Some(prefs) = super::RECORD_PREFS_CHANGED.lock().unwrap().take()
            {
                app.config.record = prefs;
                app.config.save();
            }
            LRESULT(0)
        }
        super::WM_STEPS_WAKE => {
            if let Some(app) = app_from(hwnd) {
                app.drain_steps();
            }
            LRESULT(0)
        }
        super::WM_STEPS_BAR_ACTION => {
            if let Some(app) = app_from(hwnd) {
                app.handle_steps_action(wparam, lparam);
            }
            LRESULT(0)
        }
        super::WM_STEPS_EXPORT => {
            if let Some(app) = app_from(hwnd) {
                app.finish_steps_export();
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            super::countdown::cancel_active();
            super::cloud_pill::hide();
            super::history_search::close_if_open();
            super::gmouse::shutdown();
            if let Some(app) = app_from(hwnd) {
                app.finish_steps_on_exit();
                app.save_pin_session();
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        super::WM_ACTIVATE => {
            if let Some(app) = app_from(hwnd) {
                if app.settings_open {
                    crate::settings::panel::focus_existing();
                } else {
                    let palette = crate::theme::palette(crate::theme::resolve(app.config.theme));
                    super::cloud_pill::show_notice(
                        hwnd,
                        "Loupe 已在托盘运行",
                        super::cloud_pill::NoticeTone::Neutral,
                        1_800,
                        palette,
                    );
                }
            }
            LRESULT(0)
        }
        WM_COUNTDOWN_FIRE => {
            if let Some(app) = app_from(hwnd) {
                app.start_capture();
            }
            LRESULT(0)
        }
        WM_COPYDATA => {
            if let Some(app) = app_from(hwnd)
                && lparam.0 != 0
            {
                let cds = unsafe { &*(lparam.0 as *const windows::Win32::System::DataExchange::COPYDATASTRUCT) };
                if cds.dwData == super::COPYDATA_PIN_FILE && !cds.lpData.is_null() && cds.cbData > 0 {
                    let slice = unsafe { std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize) };
                    if let Ok(path_str) = std::str::from_utf8(slice) {
                        let path = std::path::PathBuf::from(path_str);
                        if crate::pin::create_from_file(
                            &path,
                            app.hinstance,
                            crate::settings::PinPosition::Center,
                            app.config.pin_border,
                        )
                        .is_ok()
                        {
                            app.arm_ocr_idle_timer();
                        }
                    }
                }
            }
            LRESULT(1)
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as u16;
            if let Some(app) = app_from(hwnd) {
                app.handle_command(id);
                super::gmouse::sync(hwnd, &app.config);
            }
            LRESULT(0)
        }
        WM_TRAY => {
            if let Some(app) = app_from(hwnd) {
                app.handle_tray(lparam);
                super::gmouse::sync(hwnd, &app.config);
            }
            LRESULT(0)
        }
        WM_HOTKEY => {
            let id = wparam.0 as i32;
            if let Some(app) = app_from(hwnd) {
                app.handle_hotkey(id);
            }
            LRESULT(0)
        }
        WM_INPUT => {
            // Raw Input：鼠标中键 / 侧键热键。
            // 必须交 DefWindowProc 处理 RIM_INPUT 的输入缓冲清理。
            if let Some(app) = app_from(hwnd)
                && let Some(vk) = crate::app::mouse::pressed_vk(lparam)
            {
                if crate::app::mouse::debug_enabled() {
                    eprintln!("[loupe] WM_INPUT 鼠标键 vk={vk:#x}");
                }
                app.handle_mouse_hotkey(vk);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        super::WM_TRANSLATE_STARTED => {
            if let Some(app) = app_from(hwnd)
                && let Some(meta) = crate::translate::take_started()
            {
                let palette = crate::theme::palette(crate::theme::resolve(app.config.theme));
                super::cloud_pill::show_loading(hwnd, meta.generation, meta.label, palette);
            }
            LRESULT(0)
        }
        super::WM_TRANSLATE_DONE => {
            if let Some(app) = app_from(hwnd)
                && let Some(output) = crate::translate::take_output()
            {
                super::cloud_pill::hide_if_gen(output.generation);
                let palette = crate::theme::palette(crate::theme::resolve(app.config.theme));
                match output.result {
                    // 完整结果同时进剪贴板并贴到屏幕，并用胶囊提示字数
                    Ok(text) => {
                        if matches!(
                            output.kind,
                            crate::translate::JobKind::Ocr
                                | crate::translate::JobKind::Document
                                | crate::translate::JobKind::Formula
                                | crate::translate::JobKind::FormulaOmml
                        ) {
                            let _ = crate::output::history::apply_async_ocr_result(output.generation, &text);
                        }
                        let copied = output.ticket.text(&text).is_ok();
                        let count = text.chars().count();
                        let notice = if copied {
                            format!("{} · 已复制 {count} 字", output.kind.done_label())
                        } else {
                            format!("{} · 未改动剪贴板，共 {count} 字", output.kind.done_label())
                        };
                        super::cloud_pill::show_notice(
                            hwnd,
                            &notice,
                            super::cloud_pill::NoticeTone::Success,
                            2_000,
                            palette,
                        );
                        if let Some((pixels, doc)) = output.layout {
                            if let Err(e) = crate::pin::create_document(
                                pixels,
                                Vec::new(),
                                app.hinstance,
                                app.config.pin_position,
                                None,
                                app.config.pin_border,
                                crate::pin::Recognition::Ready(doc),
                                false,
                            ) {
                                super::message_box(Some(hwnd), &e, MB_OK | MB_ICONERROR);
                            }
                        } else {
                            crate::pin::pin_text(&text, app.hinstance, app.config.pin_position, app.config.pin_border);
                        }
                    }
                    Err(error) => {
                        let brief = super::cloud_pill::truncate_notice(&error, 90);
                        let notice = if brief.is_empty() {
                            "云端请求失败".to_string()
                        } else {
                            brief
                        };
                        super::cloud_pill::show_notice(
                            hwnd,
                            &notice,
                            super::cloud_pill::NoticeTone::Error,
                            4_500,
                            palette,
                        );
                    }
                }
            }
            LRESULT(0)
        }
        super::WM_DELIVERY => {
            if let Some(app) = app_from(hwnd) {
                app.receive_delivery(wparam.0);
            }
            LRESULT(0)
        }
        WM_PIN_EDIT_REQUEST => {
            // 贴图窗口请求进入标注编辑：主线程起编辑覆盖层
            if let Some(app) = app_from(hwnd) {
                app.start_pin_edit(HWND(wparam.0 as *mut core::ffi::c_void));
            }
            LRESULT(0)
        }
        WM_PIN_SAVE_REQUEST => {
            // 贴图右键「另存为」：主线程弹原生保存对话框
            if let Some(app) = app_from(hwnd) {
                app.save_pin_as(HWND(wparam.0 as *mut core::ffi::c_void));
            }
            LRESULT(0)
        }
        super::WM_BEAUTIFY_CHANGED => {
            if let Some(app) = app_from(hwnd) {
                app.config.beautify_enabled = wparam.0 != 0;
                app.config.save();
            }
            LRESULT(0)
        }
        WM_OVERLAY_DONE => {
            if let Some(app) = app_from(hwnd) {
                app.restore_pin_hotkey();
                // 本次保存用过对话框的话，记住格式与目录供下次默认
                let mut changed = false;
                if let Some(ext) = crate::output::recent::last_save_ext_take() {
                    app.config.last_save_ext = Some(ext);
                    changed = true;
                }
                if let Some(dir) = crate::output::recent::last_save_dir_take() {
                    app.config.last_save_dir = Some(dir);
                    changed = true;
                }
                // 本次改过色块颜色的话，记住它们
                if let Some(colors) = crate::editor::colors_take() {
                    app.config.swatch_colors = colors;
                    changed = true;
                }
                // 上次选中的色块（含渐变）也记住，下次截图沿用
                if let Some(i) = crate::editor::color_index_take() {
                    app.config.color_index = i;
                    changed = true;
                }
                // 本次改过线型的话，记住它
                if let Some(line) = crate::editor::line_take() {
                    app.config.line_style = line;
                    changed = true;
                }
                // 本次改过箭头样式的话，记住它
                if let Some(arrow) = crate::editor::arrow_style_take() {
                    app.config.arrow_style = arrow;
                    changed = true;
                }
                // 本次改过聚光灯透明度的话，记住它
                if let Some(opacity) = crate::editor::glow_opacity_take() {
                    app.config.glow_opacity = opacity;
                    changed = true;
                }
                // 本次改过徽标形态的话，记住它
                if let Some(mark) = crate::editor::badge_take() {
                    app.config.badge_mark = mark;
                    changed = true;
                }
                // 覆盖层内可能通过工具栏识字下拉或 OCR 浮动条切换了引擎/偏好，先同步内存副本防止后续保存回退旧值
                app.config.cloud_ocr.engine = crate::translate::cloud_ocr_engine();
                app.config.tuning = crate::settings::tuning::get();
                if let Some(ac) = crate::longshot::runtime_auto_crop() {
                    app.config.longshot_auto_crop = ac;
                }
                super::gmouse::sync(hwnd, &app.config);
                if changed {
                    app.config.save();
                }
                // 贴图编辑未走完成消息（取消 / 复制 / 保存）：把隐藏的贴图恢复显示
                if let Some(target) = app.pin_edit_target.take() {
                    crate::pin::show(target);
                }
                app.arm_ocr_idle_timer();
            }
            LRESULT(0)
        }
        WM_PIN_BORDER_CHANGED => {
            // 贴图窗口内快捷键切了边框：更新默认配置
            if let Some(app) = app_from(hwnd) {
                app.toggle_pin_border();
            }
            LRESULT(0)
        }
        crate::update::notify::WM_UPDATE_FOUND => {
            // 后台检查发现新版本：弹托盘气泡，设置面板关于页可看详情
            if let Some(app) = app_from(hwnd)
                && let crate::update::state::Phase::Available { version } = crate::update::state::phase()
            {
                app.balloon("Loupe 有新版本", &format!("v{version} 已发布，点托盘图标打开设置更新"));
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn app_from(hwnd: HWND) -> Option<&'static mut App> {
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
        if ptr == 0 { None } else { Some(&mut *(ptr as *mut App)) }
    }
}
