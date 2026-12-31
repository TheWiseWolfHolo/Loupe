// SPDX-License-Identifier: GPL-3.0-only
//! 应用壳：单实例、隐藏消息窗口、托盘、热键、自启、主题变更。
//! 拆分：`run` 入口与 `App` 状态见本文件，消息处理器在 `actions`，窗口过程在 `wndproc`，
//! 托盘在 `tray`，热键在 `hotkey`，自启在 `autostart`。

mod actions;
mod agent;
pub mod autostart;
pub mod cloud_pill;
pub mod countdown;
pub mod custom_shot;
pub(crate) mod delivery;
pub mod elevate;
mod explorer_sel;
pub mod filedlg;
pub mod game_guard;
pub mod gmouse;
pub mod history_search;
pub(crate) mod hotkey;
pub(crate) mod mouse;
pub mod open;
mod pin_edit;
pub(crate) mod pointer;
pub mod popmenu;
pub(crate) mod services;
pub mod shell_menu;
mod steps;
mod tray;
mod wndproc;

use std::sync::atomic::AtomicBool;
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HINSTANCE, HWND, LPARAM, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use crate::settings::Config;
use wndproc::create_message_window;

/// 消息窗口类名（`FindWindowW` 唤起已有实例时用到）。
pub const WINDOW_CLASS: PCWSTR = w!("loupe.hidden");
const MUTEX_NAME: PCWSTR = w!("Local\\loupe.single.instance");
const WM_TRAY: u32 = WM_APP + 1;
pub(super) const WM_ACTIVATE: u32 = WM_APP + 2; // 单实例唤起已有实例
pub(crate) const WM_DELIVERY: u32 = WM_APP + 3;
/// 覆盖层线程 → 主窗口：截图已结束，重注册被撤销的贴图热键（防 F3 双触发）。
pub const WM_OVERLAY_DONE: u32 = WM_APP + 4;
/// 贴图窗口 → 主窗口：贴图内边框快捷键已切换（更新默认配置）。
pub const WM_PIN_BORDER_CHANGED: u32 = WM_APP + 5;
// WM_APP + 6 / + 7 曾用于 OCR 请求与「自动复制」开关（已随 OCR 功能移除，编号不复用）。
/// 贴图窗口 → 主窗口：请求进入标注编辑（wparam = 贴图句柄）。
pub const WM_PIN_EDIT_REQUEST: u32 = WM_APP + 8;

/// 贴图窗口 → 主窗口：请求「另存为」（wparam = 贴图句柄）。
pub const WM_PIN_SAVE_REQUEST: u32 = WM_APP + 10;
/// 延时倒计时胶囊 → 主窗口：倒计时归零，立即启动截图。
pub const WM_COUNTDOWN_FIRE: u32 = WM_APP + 11;
/// 本机 Agent 管道线程投递请求后唤醒主线程。
pub(crate) const WM_AGENT_REQUEST: u32 = WM_APP + 12;
pub(crate) const WM_AGENT_OCR_DONE: u32 = WM_APP + 13;
const WM_RECORD_PREFS_CHANGED: u32 = WM_APP + 14;
pub(crate) const WM_STEPS_WAKE: u32 = WM_APP + 15;
pub(crate) const WM_STEPS_BAR_ACTION: u32 = WM_APP + 16;
const WM_STEPS_EXPORT: u32 = WM_APP + 17;

/// 后台翻译完成，译文在 `translate::take_result` 里。
pub const WM_TRANSLATE_DONE: u32 = WM_APP + 19;

/// 云端任务已启动（请求发出前投递，用于立即展示实时进度胶囊）。
pub const WM_TRANSLATE_STARTED: u32 = WM_APP + 24;
pub(crate) const WM_BEAUTIFY_CHANGED: u32 = WM_APP + 25;
static RECORD_PREFS_CHANGED: std::sync::Mutex<Option<crate::record::RecordPrefs>> = std::sync::Mutex::new(None);

/// 截图覆盖层是否在运行（跨线程；截图期间撤销全局贴图热键）。
/// 鼠标热键（`mouse`）共用：截图期间同样不响应鼠标贴图键。
static OVERLAY_RUNNING: AtomicBool = AtomicBool::new(false);

pub const ID_TRAY: u32 = 1;
pub const ID_HOTKEY_SHOT: i32 = 101;
pub const ID_HOTKEY_PIN: i32 = 102;
pub const ID_HOTKEY_TOGGLE_PINS: i32 = 103;
pub const ID_HOTKEY_RECORD: i32 = 104;
pub const ID_HOTKEY_RESTORE_PIN: i32 = 105;
pub const ID_HOTKEY_CUSTOM_SHOT: i32 = 106;
pub const ID_HOTKEY_LIVE_PIN: i32 = 107;
pub const ID_HOTKEY_TOPMOST_TOGGLE: i32 = 108;
pub const ID_HOTKEY_STEPS: i32 = 109;
pub const ID_HOTKEY_EXPLORER_PIN: i32 = 110;

/// 托盘菜单项 id（供 `tray` 子模块使用）。
pub const IDM_SHOT: usize = 40001;
pub const IDM_PIN: usize = 40002;
pub const IDM_UNPASS: usize = 40005;
pub const IDM_TOGGLE_PINS: usize = 40006;
pub const IDM_RESTORE_PIN: usize = 40007;
pub const IDM_SHOT_DELAY_3: usize = 40008;
pub const IDM_SHOT_DELAY_5: usize = 40009;
pub const IDM_RECORD: usize = 40010;
pub const IDM_CUSTOM_SHOT: usize = 40011;
pub const IDM_LIVE_PIN: usize = 40012;
pub const IDM_QR_PIN: usize = 40013;
pub const IDM_STEPS: usize = 40014;
pub const IDM_HISTORY_SEARCH: usize = 40015;
pub const IDM_RESTART_ADMIN: usize = 40016;
pub const IDM_EXPLORER_PIN: usize = 40017;
pub const IDM_PIN_GROUPS: usize = 40018;
pub const IDM_RECOVER_STEPS: usize = 40021;
pub const IDM_RESUME: usize = 40020;
pub const IDM_SERVICES: usize = 40019;
pub const IDM_SETTINGS: usize = 40003;
pub const IDM_EXIT: usize = 40004;

/// 保留定时器 ID 常量（本地离线版不再在启动时触发上游联网更新）。
pub const TIMER_UPDATE_CHECK: usize = 0x7B01;
/// 一次性 5 分钟空闲定时器：到期后卸载空闲的本地 OCR 会话并立即销毁定时器（待机 0 轮询）。
pub const TIMER_OCR_IDLE: usize = 0x7B02;
/// 一次性延时截图定时器（3s / 5s，用于捕捉悬停菜单与弹出浮层）。
pub const TIMER_DELAYED_CAPTURE: usize = 0x7B03;

/// 应用运行时状态。
pub struct App {
    pub config: Config,
    pub hwnd: HWND,
    pub hinstance: HINSTANCE,
    /// 设置面板是否已打开（防托盘菜单重入）。
    pub settings_open: bool,
    /// 托盘图标补加重试次数（explorer 未就绪时用定时器重试）。
    pub tray_retry: u8,
    /// 正在被编辑的贴图：完成后写回；取消 / 复制 / 保存后恢复显示。
    pub pin_edit_target: Option<HWND>,
    steps: Option<steps::StepSession>,
}

/// `WM_COPYDATA` 载荷标识：资源管理器右键 `--pin-file <path>` 转发给已有实例贴图。
pub const COPYDATA_PIN_FILE: usize = 0x4C50_494E;

/// 入口：单实例检查 → 创建消息窗口 → 托盘 / 热键 → 消息循环。
/// 返回进程退出码。
pub fn run() -> i32 {
    let cli_args: Vec<String> = std::env::args().collect();
    if cli_args
        .get(1)
        .is_some_and(|arg| arg == crate::ocr::worker::WORKER_FLAG)
    {
        return match cli_args.get(2) {
            Some(dir) => crate::ocr::worker::serve(dir.into()),
            None => 2,
        };
    }
    let wait_restart = cli_args.get(1).is_some_and(|arg| arg == elevate::RESTART_FLAG);
    let forward_args: &[String] = if wait_restart { &cli_args[2..] } else { &cli_args[1..] };
    if let Some(code) = crate::agent::cli::dispatch(forward_args) {
        return code;
    }
    let pin_file = shell_menu::parse_pin_file_arg(&cli_args);

    let Some(instance_mutex) = acquire_single_instance(pin_file.as_deref(), wait_restart) else {
        // 已有实例在运行，已向其发送唤起或贴图文件消息，本进程直接退出。
        return 0;
    };

    // 正常启动时静默清理上次更新遗留的 .old / .new 文件和临时更新辅助程序
    crate::update::install::cleanup_stale_files();

    let config = match Config::load() {
        Ok(config) => config,
        Err(error) => {
            message_box(None, &error, MB_OK | MB_ICONERROR);
            return 1;
        }
    };
    let hinstance: HINSTANCE = unsafe { GetModuleHandleW(None) }.unwrap_or_default().into();

    let hwnd = match create_message_window(hinstance) {
        Ok(hwnd) => hwnd,
        Err(msg) => {
            message_box(None, &msg, MB_OK | MB_ICONERROR);
            return 1;
        }
    };

    crate::output::clipboard::set_owner(hwnd);
    crate::ocr::register_idle_arm_hwnd(hwnd);
    let mut app = Box::new(App {
        config,
        hwnd,
        hinstance,
        settings_open: false,
        tray_retry: 0,
        pin_edit_target: None,
        steps: None,
    });
    // 先存窗口用户数据：wndproc 通过它访问 App，而 ensure_tray / register_hotkeys
    // 都可能触发消息（如 explorer 刚就绪时的 TaskbarCreated），早于此刻会丢图标。
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, &mut *app as *mut App as isize);
    }
    app.ensure_tray();
    app.maybe_warn_no_modifier_clash();
    app.register_hotkeys();
    // 鼠标键热键：RegisterHotKey 不支持，改订阅 Raw Input
    mouse::install(hwnd, mouse::wanted(&app.config.hotkey));
    // 贴图内边框快捷键（非全局热键：仅贴图窗口聚焦时生效）
    crate::pin::set_border_key(app.config.hotkey.border_key, app.config.hotkey.border_modifiers);
    crate::pin::set_double_click_thumbnail(app.config.pin_double_click == crate::settings::PinDoubleClick::Thumbnail);
    crate::pin::set_all_desktops_default(app.config.pin_all_desktops);
    crate::pin::set_shake_hide_others(app.config.pin_shake_hide_others);
    crate::translate::set_config(&app.config.translate);
    crate::translate::set_cloud_ocr_config(&app.config.cloud_ocr);
    crate::settings::tuning::set(app.config.tuning);
    gmouse::sync(hwnd, &app.config);
    app.sync_pin_theme();
    if let Err(error) = crate::agent::pipe::start(hwnd) {
        eprintln!("[loupe] Agent 管道启动失败：{}", error.message);
    }
    crate::update::notify::register_main(hwnd);
    if app.config.auto_check_update {
        unsafe {
            let _ = SetTimer(Some(hwnd), TIMER_UPDATE_CHECK, 12_000, None);
        }
    }
    if app.config.restore_pins_on_startup {
        app.restore_pin_session();
    }
    if let Some(path) = pin_file
        && crate::pin::create_from_file(
            &path,
            app.hinstance,
            crate::settings::PinPosition::Center,
            app.config.pin_border,
        )
        .is_ok()
    {
        app.arm_ocr_idle_timer();
    }

    unsafe {
        let mut msg = MSG::default();
        loop {
            let ret = GetMessageW(&mut msg, None, 0, 0);
            if ret.0 == 0 {
                break; // WM_QUIT
            }
            let _ = TranslateMessage(&msg);
            let _ = DispatchMessageW(&msg);
        }
    }
    // 窗口随 WM_CLOSE 销毁（WM_DESTROY → PostQuitMessage 退出循环），这时
    // 不能再经 GetWindowLongPtrW 取回 Box（句柄已无效，返回值不可靠），
    // 直接用局部变量恢复 Box 并移除托盘图标。
    app.remove_tray();
    gmouse::shutdown();
    crate::pin::flush_closed_history();
    crate::ocr::worker::shutdown();
    if let Some(mutex) = instance_mutex {
        unsafe {
            let _ = CloseHandle(mutex);
        }
    }
    0
}

const INSTANCE_FIND_RETRIES: usize = 25;
const INSTANCE_FIND_DELAY: Duration = Duration::from_millis(20);

/// 短退避轮询辅助：首次立即探测，未命中时最多重试 `max_retries` 次（默认 20ms x 25 = 500ms）。
fn poll_with_backoff<T>(max_retries: usize, delay: Duration, mut probe: impl FnMut() -> Option<T>) -> Option<T> {
    for attempt in 0..=max_retries {
        if let Some(found) = probe() {
            return Some(found);
        }
        if attempt < max_retries && !delay.is_zero() {
            std::thread::sleep(delay);
        }
    }
    None
}

fn find_existing_instance_window() -> Option<HWND> {
    poll_with_backoff(INSTANCE_FIND_RETRIES, INSTANCE_FIND_DELAY, || {
        let hwnd = unsafe { FindWindowW(WINDOW_CLASS, None) }.unwrap_or_default();
        (!hwnd.0.is_null()).then_some(hwnd)
    })
}

/// 单实例：命名 Mutex 已存在说明已有实例，唤起（或转发 `--pin-file`）后返回 `None`。
/// 管理员提权重启场景（`wait_restart == true`）最多短暂等待 3 秒，待旧实例释放互斥锁后无缝接管。
fn acquire_single_instance(
    pin_file: Option<&std::path::Path>,
    wait_restart: bool,
) -> Option<Option<windows::Win32::Foundation::HANDLE>> {
    let max_attempts = if wait_restart { 60usize } else { 1usize };
    for attempt in 0..max_attempts {
        match unsafe { CreateMutexW(None, false, MUTEX_NAME) } {
            Ok(mutex) => {
                if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
                    unsafe {
                        let _ = CloseHandle(mutex);
                    }
                    if attempt + 1 < max_attempts {
                        std::thread::sleep(Duration::from_millis(50));
                        continue;
                    }
                    if let Some(hwnd) = find_existing_instance_window() {
                        if let Some(path) = pin_file {
                            let bytes = path.to_string_lossy().into_owned().into_bytes();
                            let cds = windows::Win32::System::DataExchange::COPYDATASTRUCT {
                                dwData: COPYDATA_PIN_FILE,
                                cbData: bytes.len() as u32,
                                lpData: bytes.as_ptr() as *mut core::ffi::c_void,
                            };
                            let _ = unsafe {
                                SendMessageW(
                                    hwnd,
                                    WM_COPYDATA,
                                    Some(WPARAM(0)),
                                    Some(LPARAM(&cds as *const _ as isize)),
                                )
                            };
                        } else {
                            let _ = unsafe { PostMessageW(Some(hwnd), WM_ACTIVATE, WPARAM(0), LPARAM(0)) };
                        }
                    }
                    return None;
                } else {
                    return Some(Some(mutex));
                }
            }
            Err(_) => return Some(None),
        }
    }
    None
}

/// 程序主图标资源（app.rc 中的 ID=1）。
pub fn icon_resource() -> PCWSTR {
    PCWSTR::from_raw(std::ptr::without_provenance(1))
}

/// 弹消息框（UTF-8 → UTF-16 缓冲随调用存活，避免临时指针悬垂）。
/// `owner` 为 None 时使用当前活动窗口；`flags` 为 MB_* 组合。
pub fn message_box(owner: Option<HWND>, text: &str, flags: MESSAGEBOX_STYLE) {
    let ws: Vec<u16> = text.encode_utf16().chain([0]).collect();
    let title: Vec<u16> = crate::brand::APP_NAME.encode_utf16().chain([0]).collect();
    unsafe { MessageBoxW(owner, PCWSTR(ws.as_ptr()), PCWSTR(title.as_ptr()), flags) };
}

/// 将字符串写入固定长度 u16 数组（用于 NOTIFYICONDATAW.szTip 等）。
pub fn wide_array<const N: usize>(s: &str) -> [u16; N] {
    let mut arr = [0u16; N];
    for (dst, value) in arr[..N - 1].iter_mut().zip(s.encode_utf16()) {
        *dst = value;
    }
    arr
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poll_with_backoff_retries_until_found_or_exhausted() {
        let mut tries = 0usize;
        let hit = poll_with_backoff(5, Duration::ZERO, || {
            tries += 1;
            (tries == 4).then_some(42)
        });
        assert_eq!(hit, Some(42));
        assert_eq!(tries, 4);

        let mut miss_tries = 0usize;
        let miss: Option<i32> = poll_with_backoff(3, Duration::ZERO, || {
            miss_tries += 1;
            None
        });
        assert_eq!(miss, None);
        assert_eq!(miss_tries, 4, "首次探测 + 3 次退避重试共 4 次");
    }
}
