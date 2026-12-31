// SPDX-License-Identifier: GPL-3.0-only
//! 托盘图标与右键菜单。
//! 右键菜单为自绘弹出窗口（见 `popmenu`）：无边框 + 阴影、单击选中 / 双击执行，
//! 颜色跟随主题调色板（系统原生菜单固定跟随 Windows 主题，深色设置下仍白底且带边框）。

use windows::Win32::Foundation::{GetLastError, LPARAM, WPARAM};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

use super::{
    App, ID_TRAY, IDM_CUSTOM_SHOT, IDM_EXIT, IDM_EXPLORER_PIN, IDM_HISTORY_SEARCH, IDM_LIVE_PIN, IDM_PIN,
    IDM_PIN_GROUPS, IDM_QR_PIN, IDM_RECORD, IDM_RESTART_ADMIN, IDM_RESTORE_PIN, IDM_SERVICES, IDM_SETTINGS, IDM_SHOT,
    IDM_SHOT_DELAY_3, IDM_SHOT_DELAY_5, IDM_STEPS, IDM_TOGGLE_PINS, IDM_UNPASS, WM_TRAY, elevate, icon_resource,
    popmenu, wide_array,
};
use std::mem::size_of;
use std::sync::OnceLock;

/// `TaskbarCreated` 广播消息 ID（惰性注册，会话内全局唯一）。
static TASKBAR_CREATED: OnceLock<u32> = OnceLock::new();

/// 托盘图标补加定时器 ID（`WM_TIMER` 里按它识别）。
pub(super) const TIMER_TRAY_RETRY: usize = 0x7A01;
/// 补加次数上限与间隔：explorer 刚启动时通知区可能未就绪，NIM_ADD 会失败。
/// 5s × 36 = 3 分钟：开机自启时 explorer 可能晚到两分钟（#77 实测晚 114 秒），
/// 只在失败态才计时器，不违反待机 0% CPU 红线。
const TRAY_RETRY_MAX: u8 = 36;
const TRAY_RETRY_MS: u32 = 5000;

/// `TaskbarCreated` 注册消息 ID（0 表示注册失败）。
/// 同时供 `wndproc` 用 `ChangeWindowMessageFilterEx` 放行 UIPI 拦截。
pub fn taskbar_created_message() -> u32 {
    *TASKBAR_CREATED.get_or_init(|| unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) })
}

/// 是否为 `TaskbarCreated` 广播：explorer 启动或重启后任务栏通知区重建。
/// 开机自启早于 explorer 就绪时首次 `NIM_ADD` 会失败且不报错，收到该广播时补加图标。
pub fn is_taskbar_created(msg: u32) -> bool {
    let id = taskbar_created_message();
    id != 0 && msg == id
}

impl App {
    /// 按系统托盘小图标真实 DPI 尺寸加载 `app.ico` 对应帧，避免 32px 硬缩发糊。
    fn load_tray_icon(&self) -> HICON {
        unsafe {
            LoadImageW(
                Some(self.hinstance),
                icon_resource(),
                IMAGE_ICON,
                GetSystemMetrics(SM_CXSMICON),
                GetSystemMetrics(SM_CYSMICON),
                LR_DEFAULTCOLOR,
            )
            .map(|h| HICON(h.0))
            .unwrap_or_else(|_| LoadIconW(Some(self.hinstance), icon_resource()).unwrap_or_default())
        }
    }

    /// 添加托盘图标，返回是否成功。私有：外部一律走 `ensure_tray` / `restore_tray`。
    fn init_tray(&self) -> bool {
        let hicon = self.load_tray_icon();
        let nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: ID_TRAY,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAY,
            hIcon: hicon,
            szTip: wide_array(crate::brand::TRAY_TIP),
            ..Default::default()
        };
        let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) }.as_bool();
        if !hicon.0.is_null() {
            unsafe {
                let _ = DestroyIcon(hicon);
            }
        }
        if !ok && std::env::var_os("LOUPE_DEBUG").is_some() {
            eprintln!("[loupe] 托盘 NIM_ADD 失败，错误码 {:?}", unsafe {
                GetLastError()
            });
        }
        ok
    }

    /// 确保托盘图标存在：失败时用定时器补加，成功则停掉定时器。
    /// 首次启动、explorer 重启（`TaskbarCreated`）与休眠唤醒（`WM_POWERBROADCAST`）都走这里。
    pub fn ensure_tray(&mut self) {
        if self.init_tray() {
            self.tray_retry = 0;
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_TRAY_RETRY);
            }
            return;
        }
        if self.tray_retry >= TRAY_RETRY_MAX {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_TRAY_RETRY);
            }
            return;
        }
        self.tray_retry += 1;
        unsafe { SetTimer(Some(self.hwnd), TIMER_TRAY_RETRY, TRAY_RETRY_MS, None) };
    }

    /// 通知区重建后重加托盘图标：清零重试计数再走 `ensure_tray`。
    /// 供 `TaskbarCreated` 与休眠唤醒使用；定时器重试本身必须直接调 `ensure_tray`，
    /// 否则计数被反复清零会无限重试。
    pub fn restore_tray(&mut self) {
        self.tray_retry = 0;
        self.ensure_tray();
    }

    /// 托盘气泡提示：静默检查发现新版本时用，不用模态框打断用户。
    pub fn balloon(&self, title: &str, text: &str) {
        let mut nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: ID_TRAY,
            uFlags: NIF_INFO,
            ..Default::default()
        };
        nid.szInfoTitle = wide_array::<64>(title);
        nid.szInfo = wide_array::<256>(text);
        nid.dwInfoFlags = NIIF_INFO;
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    /// 移除托盘图标。
    pub fn remove_tray(&self) {
        let nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: ID_TRAY,
            ..Default::default()
        };
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        }
    }

    /// 托盘回调：左键按配置执行截图或截图并贴图，中键从剪贴板贴图，右键弹出菜单。
    pub fn handle_tray(&mut self, lparam: LPARAM) {
        let msg = u32::from((lparam.0 & 0xFFFF) as u16);
        match msg {
            WM_LBUTTONUP => match self.config.tray_left_action {
                crate::settings::TrayLeftAction::Capture => self.start_capture(),
                crate::settings::TrayLeftAction::CaptureAndPin => self.start_capture_and_pin(),
            },
            WM_MBUTTONUP => {
                match crate::pin::from_clipboard(self.hinstance, self.config.pin_position, self.config.pin_border) {
                    crate::pin::ClipboardPinResult::Pinned => self.arm_ocr_idle_timer(),
                    crate::pin::ClipboardPinResult::Empty => {
                        let palette = crate::theme::palette(crate::theme::resolve(self.config.theme));
                        super::cloud_pill::show_notice(
                            self.hwnd,
                            "剪贴板暂无可贴图内容",
                            super::cloud_pill::NoticeTone::Neutral,
                            1_800,
                            palette,
                        );
                    }
                    crate::pin::ClipboardPinResult::Debounced | crate::pin::ClipboardPinResult::Failed => {}
                }
            }
            WM_RBUTTONUP => self.show_tray_menu(),
            _ => {}
        }
    }

    /// 右键托盘自绘菜单：主入口精简至 9-10 项清晰分组，低频扩展收进次级菜单，零删功能且一目了然。
    fn show_tray_menu(&mut self) {
        use popmenu::MenuIcon;
        const IDM_SUB_MORE_SHOT: usize = 0x9001;
        const IDM_SUB_MORE_PIN: usize = 0x9002;
        const IDM_SUB_MAINT: usize = 0x9003;

        let hk = &self.config.hotkey;
        let shortcut = |key, mods| {
            if key == crate::settings::UNBOUND {
                String::new()
            } else {
                crate::settings::hotkey::key_name(key, mods)
            }
        };
        let mut items = vec![
            popmenu::Item::new(IDM_SHOT, "截图")
                .with_icon(MenuIcon::Capture)
                .with_shortcut(shortcut(hk.screenshot_key, hk.screenshot_modifiers)),
            popmenu::Item::new(IDM_RECORD, "录制屏幕")
                .with_icon(MenuIcon::Record)
                .with_shortcut(shortcut(hk.record_key, hk.record_modifiers)),
            popmenu::Item::new(IDM_STEPS, "步骤记录")
                .with_icon(MenuIcon::Doc)
                .with_shortcut(shortcut(hk.steps_key, hk.steps_modifiers)),
            popmenu::Item::new(IDM_SUB_MORE_SHOT, "更多截图方式…")
                .with_icon(MenuIcon::CustomArea)
                .with_shortcut("▸"),
            popmenu::Item::new(IDM_PIN, "从剪贴板贴图")
                .with_icon(MenuIcon::Pin)
                .with_shortcut(shortcut(hk.pin_key, hk.pin_modifiers))
                .with_sep(),
        ];
        if crate::pin::count() > 0 {
            let (label, icon) = if crate::pin::all_hidden() {
                ("显示全部贴图", MenuIcon::Eye)
            } else {
                ("隐藏全部贴图", MenuIcon::EyeOff)
            };
            items.push(
                popmenu::Item::new(IDM_TOGGLE_PINS, label)
                    .with_icon(icon)
                    .with_shortcut(shortcut(hk.toggle_pins_key, hk.toggle_pins_modifiers)),
            );
        }
        items.push(
            popmenu::Item::new(IDM_SUB_MORE_PIN, "更多贴图工具…")
                .with_icon(MenuIcon::LiveWindow)
                .with_shortcut("▸"),
        );
        items.push(
            popmenu::Item::new(IDM_HISTORY_SEARCH, "截图历史搜索…")
                .with_icon(MenuIcon::Ocr)
                .with_sep(),
        );
        items.push(popmenu::Item::new(IDM_SETTINGS, "设置…").with_icon(MenuIcon::Settings));
        items.push(
            popmenu::Item::new(IDM_SUB_MAINT, "服务与系统…")
                .with_icon(MenuIcon::Lock)
                .with_shortcut("▸"),
        );
        items.push(
            popmenu::Item::new(IDM_EXIT, "退出")
                .with_icon(MenuIcon::Power)
                .with_danger()
                .with_sep(),
        );

        let palette = crate::theme::palette(crate::theme::resolve(self.config.theme));
        let Some(id) = popmenu::popup(self.hwnd, items, palette) else {
            return;
        };
        match id {
            IDM_SUB_MORE_SHOT => self.show_more_capture_menu(),
            IDM_SUB_MORE_PIN => self.show_more_pin_menu(),
            IDM_SUB_MAINT => self.show_maintenance_menu(),
            _ => self.handle_command(id as u16),
        }
    }

    /// 托盘次级菜单：更多截图方式（自定义区域 / 延时 3s & 5s / 继续编辑上次 / 找回步骤记录）。
    fn show_more_capture_menu(&mut self) {
        use popmenu::MenuIcon;
        let hk = &self.config.hotkey;
        let shortcut = |key, mods| {
            if key == crate::settings::UNBOUND {
                String::new()
            } else {
                crate::settings::hotkey::key_name(key, mods)
            }
        };
        let mut items = vec![
            popmenu::Item::new(IDM_CUSTOM_SHOT, "自定义区域截图…")
                .with_icon(MenuIcon::CustomArea)
                .with_shortcut(shortcut(hk.custom_shot_key, hk.custom_shot_modifiers)),
            popmenu::Item::new(IDM_SHOT_DELAY_3, "延时截图（3 秒）").with_icon(MenuIcon::Timer),
            popmenu::Item::new(IDM_SHOT_DELAY_5, "延时截图（5 秒）").with_icon(MenuIcon::Timer),
        ];
        if crate::output::history::can_resume() {
            items.push(
                popmenu::Item::new(super::IDM_RESUME, "继续编辑上次截图")
                    .with_icon(MenuIcon::Restore)
                    .with_sep(),
            );
        }
        items.push(
            popmenu::Item::new(super::IDM_RECOVER_STEPS, "找回步骤记录…")
                .with_icon(MenuIcon::Doc)
                .with_sep(),
        );
        let palette = crate::theme::palette(crate::theme::resolve(self.config.theme));
        if let Some(id) = popmenu::popup(self.hwnd, items, palette) {
            self.handle_command(id as u16);
        }
    }

    /// 托盘次级菜单：更多贴图工具（实时窗 / 选中文件 / 二维码 / 分组 / 恢复 / 取消穿透）。
    fn show_more_pin_menu(&mut self) {
        use popmenu::MenuIcon;
        let hk = &self.config.hotkey;
        let shortcut = |key, mods| {
            if key == crate::settings::UNBOUND {
                String::new()
            } else {
                crate::settings::hotkey::key_name(key, mods)
            }
        };
        let mut items = vec![
            popmenu::Item::new(IDM_LIVE_PIN, "窗口实时贴图")
                .with_icon(MenuIcon::LiveWindow)
                .with_shortcut(shortcut(hk.live_pin_key, hk.live_pin_modifiers)),
            popmenu::Item::new(IDM_EXPLORER_PIN, "贴图资源管理器选中项")
                .with_icon(MenuIcon::File)
                .with_shortcut(shortcut(hk.explorer_pin_key, hk.explorer_pin_modifiers)),
            popmenu::Item::new(IDM_QR_PIN, "从剪贴板生成二维码贴图").with_icon(MenuIcon::Qr),
        ];
        let mut need_sep = true;
        if crate::pin::count() > 0 && crate::pin::has_custom_groups() {
            let mut it = popmenu::Item::new(IDM_PIN_GROUPS, "贴图分组…").with_icon(MenuIcon::Table);
            if need_sep {
                it = it.with_sep();
                need_sep = false;
            }
            items.push(it);
        }
        if crate::pin::history_count() > 0 {
            let mut it = popmenu::Item::new(IDM_RESTORE_PIN, "恢复最近关闭的贴图")
                .with_icon(MenuIcon::Restore)
                .with_shortcut(shortcut(hk.restore_pin_key, hk.restore_pin_modifiers));
            if need_sep {
                it = it.with_sep();
                need_sep = false;
            }
            items.push(it);
        }
        if crate::pin::any_passthrough() {
            let mut it = popmenu::Item::new(IDM_UNPASS, "取消全部贴图穿透").with_icon(MenuIcon::Mouse);
            if need_sep {
                it = it.with_sep();
            }
            items.push(it);
        }
        let palette = crate::theme::palette(crate::theme::resolve(self.config.theme));
        if let Some(id) = popmenu::popup(self.hwnd, items, palette) {
            self.handle_command(id as u16);
        }
    }

    /// 托盘次级菜单：服务协议与权限管理。
    fn show_maintenance_menu(&mut self) {
        use popmenu::MenuIcon;
        let mut items = vec![popmenu::Item::new(IDM_SERVICES, "服务协议与文本处理…").with_icon(MenuIcon::Settings)];
        if !elevate::is_elevated() {
            items.push(popmenu::Item::new(IDM_RESTART_ADMIN, "以管理员身份重启").with_icon(MenuIcon::Lock));
        }
        let palette = crate::theme::palette(crate::theme::resolve(self.config.theme));
        if let Some(id) = popmenu::popup(self.hwnd, items, palette) {
            self.handle_command(id as u16);
        }
    }

    /// 菜单项分发。
    pub fn handle_command(&mut self, id: u16) {
        match id as usize {
            IDM_SHOT => self.start_capture(),
            IDM_CUSTOM_SHOT => self.open_custom_shot(),
            IDM_RECORD => self.start_record(),
            IDM_STEPS => self.start_steps(),
            super::IDM_RECOVER_STEPS => self.recover_steps(),
            IDM_SHOT_DELAY_3 => self.start_delayed_capture(3),
            IDM_SHOT_DELAY_5 => self.start_delayed_capture(5),
            // 热键被清空时的贴图退路
            IDM_PIN => {
                match crate::pin::from_clipboard(self.hinstance, self.config.pin_position, self.config.pin_border) {
                    crate::pin::ClipboardPinResult::Pinned => self.arm_ocr_idle_timer(),
                    crate::pin::ClipboardPinResult::Empty => {
                        let palette = crate::theme::palette(crate::theme::resolve(self.config.theme));
                        super::cloud_pill::show_notice(
                            self.hwnd,
                            "剪贴板暂无可贴图内容",
                            super::cloud_pill::NoticeTone::Neutral,
                            1_800,
                            palette,
                        );
                    }
                    crate::pin::ClipboardPinResult::Debounced | crate::pin::ClipboardPinResult::Failed => {}
                }
            }
            IDM_EXPLORER_PIN => self.pin_explorer_selection_from_tray(),
            IDM_LIVE_PIN => self.pin_active_window(),
            IDM_QR_PIN => self.qr_pin_from_clipboard(),
            IDM_TOGGLE_PINS => {
                crate::pin::toggle_hide_all();
            }
            IDM_PIN_GROUPS => self.show_pin_groups_menu(),
            IDM_RESTORE_PIN => {
                if crate::pin::restore_last(self.hinstance, self.config.pin_border) {
                    self.arm_ocr_idle_timer();
                }
            }
            IDM_UNPASS => crate::pin::clear_all_passthrough(),
            IDM_HISTORY_SEARCH => super::history_search::open(self.hwnd, self.hinstance),
            super::IDM_RESUME => self.edit_image(None),
            IDM_SERVICES => self.show_services(),
            IDM_SETTINGS => self.open_settings(),
            IDM_RESTART_ADMIN => match elevate::restart_as_admin() {
                Ok(()) => {
                    crate::ocr::worker::shutdown();
                    unsafe {
                        let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                }
                Err(msg) => {
                    let palette = crate::theme::palette(crate::theme::resolve(self.config.theme));
                    let tone = if msg == elevate::CANCELLED_MSG {
                        super::cloud_pill::NoticeTone::Neutral
                    } else {
                        super::cloud_pill::NoticeTone::Error
                    };
                    super::cloud_pill::show_notice(self.hwnd, &msg, tone, 2_400, palette);
                }
            },
            IDM_EXIT => unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            },
            _ => {}
        }
    }

    /// 托盘贴图分组快捷管理弹出菜单：显示全部分组 + 按组切换显隐 / 仅显示指定分组。
    fn show_pin_groups_menu(&self) {
        use popmenu::MenuIcon;
        let summaries = crate::pin::group_summaries();
        if summaries.is_empty() {
            return;
        }
        const ID_SHOW_ALL: usize = 1;
        const ID_TOGGLE_BASE: usize = 100;
        const ID_ONLY_BASE: usize = 1000;

        let mut items = vec![popmenu::Item::new(ID_SHOW_ALL, "显示全部分组").with_icon(MenuIcon::Eye)];
        for (idx, gs) in summaries.iter().enumerate() {
            let toggle_label = if gs.has_visible() {
                format!("隐藏「{}」({})", gs.name, gs.total)
            } else {
                format!("显示「{}」({})", gs.name, gs.total)
            };
            let toggle_icon = if gs.has_visible() {
                MenuIcon::EyeOff
            } else {
                MenuIcon::Eye
            };
            items.push(
                popmenu::Item::owned(ID_TOGGLE_BASE + idx, toggle_label)
                    .with_icon(toggle_icon)
                    .with_sep(),
            );
            items.push(
                popmenu::Item::owned(ID_ONLY_BASE + idx, format!("仅显示「{}」", gs.name)).with_icon(MenuIcon::Topmost),
            );
        }

        let palette = crate::theme::palette(crate::theme::resolve(self.config.theme));
        let Some(choice) = popmenu::popup(self.hwnd, items, palette) else {
            return;
        };
        if choice == ID_SHOW_ALL {
            crate::pin::show_all_pins();
        } else if choice >= ID_ONLY_BASE {
            if let Some(gs) = summaries.get(choice - ID_ONLY_BASE) {
                crate::pin::show_group_only(&gs.name);
            }
        } else if choice >= ID_TOGGLE_BASE
            && let Some(gs) = summaries.get(choice - ID_TOGGLE_BASE)
        {
            crate::pin::toggle_group_visibility(&gs.name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 注册得到的 TaskbarCreated 消息 ID 能被识别，普通消息不会误判。
    #[test]
    fn taskbar_created_message_is_recognized() {
        let id = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        assert_ne!(id, 0, "TaskbarCreated 应能注册成功");
        assert!(is_taskbar_created(id), "注册消息 ID 应被识别为 TaskbarCreated");
        assert!(!is_taskbar_created(WM_TRAY), "托盘回调消息不应误判");
    }
}
