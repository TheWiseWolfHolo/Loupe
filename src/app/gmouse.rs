// SPDX-License-Identifier: GPL-3.0-only
//! 全局鼠标截图：按住 Win 键直接在屏幕上拖出一块区域，不进截图界面。
//! 左键拖动贴到屏幕，中键拖动复制图片，右键拖动复制识别出的文字。
//!
//! 仅在设置启用 `tuning.global_mouse` 时才安装 `WH_MOUSE_LL` 低级钩子；关闭时完全卸载钩子并退出线程。
//! 钩子回调严格保持轻量（< 1ms，仅做状态判定与非阻塞 `PostMessageW`），所有选框窗口创建、移动、
//! 销毁与按键补发均投递到独立辅助消息窗口处理，避免触发 Windows 低级钩子超时静默摘除。

use std::cell::RefCell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use windows::Win32::Foundation::{GetLastError, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, VK_LWIN, VK_RWIN, keybd_event,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, HC_ACTION,
    HWND_MESSAGE, HWND_TOPMOST, MSG, MSLLHOOKSTRUCT, PostMessageW, PostQuitMessage, RegisterClassW, SWP_NOACTIVATE,
    SetWindowPos, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_MOUSE_LL, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_APP, WM_DESTROY, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEMOVE, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WNDCLASSW,
};
use windows::core::{PCWSTR, w};

/// 拖动结束时和物理选区一起交付给主窗口。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Pin = 1,
    Copy = 2,
    CopyText = 3,
}

impl Action {
    pub fn from_wparam(value: usize) -> Option<Self> {
        match value {
            1 => Some(Self::Pin),
            2 => Some(Self::Copy),
            3 => Some(Self::CopyText),
            _ => None,
        }
    }
}

struct Drag {
    generation: u64,
    action: Action,
    /// 松开哪个消息算结束。
    up: u32,
    start: (i32, i32),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct GameGuardState {
    pause_on_fullscreen: bool,
    ignored_processes: Vec<String>,
}

struct WorkerHandle {
    helper_hwnd: isize,
    thread: std::thread::JoinHandle<()>,
}

#[derive(Default)]
struct HelperState {
    active_gen: u64,
    border: Option<HWND>,
    edge: i32,
}

thread_local! {
    static HELPER_STATE: RefCell<HelperState> = RefCell::new(HelperState::default());
}

const HELPER_CLASS: PCWSTR = w!("loupe.gmouse.helper");
const WM_BORDER_START: u32 = WM_APP + 1;
const WM_BORDER_UPDATE: u32 = WM_APP + 2;
const WM_BORDER_END: u32 = WM_APP + 3;
const WM_GMOUSE_STOP: u32 = WM_APP + 4;

/// 小于这个边长的拖动当作误触，不截图。
const MIN_EDGE: i32 = 8;

static MAIN: AtomicIsize = AtomicIsize::new(0);
static HELPER_HWND: AtomicIsize = AtomicIsize::new(0);
static ENABLED: AtomicBool = AtomicBool::new(false);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static DRAG_GEN: AtomicU64 = AtomicU64::new(0);
static UPDATE_QUEUED: AtomicBool = AtomicBool::new(false);
static RECT_X: AtomicI32 = AtomicI32::new(0);
static RECT_Y: AtomicI32 = AtomicI32::new(0);
static RECT_W: AtomicI32 = AtomicI32::new(1);
static RECT_H: AtomicI32 = AtomicI32::new(1);

static WORKER: Mutex<Option<WorkerHandle>> = Mutex::new(None);
static DRAG: Mutex<Option<Drag>> = Mutex::new(None);
static GAME_GUARD: Mutex<GameGuardState> = Mutex::new(GameGuardState {
    pause_on_fullscreen: false,
    ignored_processes: Vec::new(),
});

/// 同步配置中的全局鼠标开关与游戏免打扰策略（幂等：按需安装或卸载低级钩子）。
pub fn sync(main: HWND, cfg: &crate::settings::Config) {
    set_game_guard(cfg.fullscreen_pause_hotkeys, &cfg.ignored_processes);
    set_enabled(main, cfg.tuning.global_mouse);
}

/// 更新全屏游戏暂停与忽略进程列表快照。
pub fn set_game_guard(pause_on_fullscreen: bool, ignored_processes: &[String]) {
    if let Ok(mut guard) = GAME_GUARD.lock() {
        guard.pause_on_fullscreen = pause_on_fullscreen;
        guard.ignored_processes.clear();
        guard.ignored_processes.extend(ignored_processes.iter().cloned());
    }
}

/// 动态启用或禁用全局鼠标低级钩子：
/// - `enabled = true` 时按需启动独立线程并安装 `WH_MOUSE_LL`；
/// - `enabled = false` 时卸载钩子并退出线程，待机零钩子开销。
pub fn set_enabled(main: HWND, enabled: bool) {
    if !main.0.is_null() {
        MAIN.store(main.0 as isize, Ordering::Release);
    }
    ENABLED.store(enabled, Ordering::Release);

    if enabled {
        let mut slot = WORKER.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel::<Result<isize, String>>();
        let spawned = std::thread::Builder::new()
            .name("loupe-gmouse".into())
            .spawn(move || worker_loop(tx));
        match spawned {
            Ok(thread) => match rx.recv_timeout(Duration::from_secs(2)) {
                Ok(Ok(helper_raw)) => {
                    *slot = Some(WorkerHandle {
                        helper_hwnd: helper_raw,
                        thread,
                    });
                }
                Ok(Err(err)) => {
                    eprintln!("[loupe] 全局鼠标钩子启动失败：{err}");
                    let _ = thread.join();
                }
                Err(_) => {
                    eprintln!("[loupe] 全局鼠标钩子初始化超时");
                }
            },
            Err(e) => {
                eprintln!("[loupe] 无法启动全局鼠标线程：{e}");
            }
        }
    } else {
        shutdown();
    }
}

/// 关闭全局鼠标线程并卸载 `WH_MOUSE_LL`（幂等，退出或关闭开关时调用）。
pub fn shutdown() {
    ENABLED.store(false, Ordering::Release);
    ACTIVE.store(false, Ordering::Release);
    UPDATE_QUEUED.store(false, Ordering::Release);
    DRAG_GEN.fetch_add(1, Ordering::AcqRel);
    if let Ok(mut drag) = DRAG.lock() {
        *drag = None;
    }

    let handle = {
        let mut slot = WORKER.lock().unwrap_or_else(|e| e.into_inner());
        slot.take()
    };
    if let Some(handle) = handle {
        HELPER_HWND.store(0, Ordering::Release);
        unsafe {
            let _ = PostMessageW(
                Some(HWND(handle.helper_hwnd as *mut _)),
                WM_GMOUSE_STOP,
                WPARAM(0),
                LPARAM(0),
            );
        }
        let _ = handle.thread.join();
    }
}

/// 当前全局鼠标钩子线程是否处于已安装运行态。
#[cfg(test)]
pub(crate) fn is_installed() -> bool {
    WORKER.lock().is_ok_and(|slot| slot.is_some())
}

fn worker_loop(ready: mpsc::Sender<Result<isize, String>>) {
    let Ok(module) = (unsafe { GetModuleHandleW(None) }) else {
        let _ = ready.send(Err("GetModuleHandleW 失败".into()));
        return;
    };
    let helper = match create_helper_window(module.into()) {
        Ok(h) => h,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    HELPER_HWND.store(helper.0 as isize, Ordering::Release);

    let hook = match unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(on_mouse), Some(module.into()), 0) } {
        Ok(h) => h,
        Err(e) => {
            HELPER_HWND.store(0, Ordering::Release);
            unsafe {
                let _ = DestroyWindow(helper);
            }
            let _ = ready.send(Err(format!("SetWindowsHookExW 失败：{e}")));
            return;
        }
    };

    // 若主线程已等待超时丢弃了接收端，立即撤钩销毁窗口并退出，防止留下失控的孤儿钩子线程。
    if ready.send(Ok(helper.0 as isize)).is_err() {
        HELPER_HWND.store(0, Ordering::Release);
        unsafe {
            let _ = UnhookWindowsHookEx(hook);
            let _ = DestroyWindow(helper);
        }
        return;
    }

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    unsafe {
        let _ = UnhookWindowsHookEx(hook);
    }
    HELPER_HWND.store(0, Ordering::Release);
    ACTIVE.store(false, Ordering::Release);
    UPDATE_QUEUED.store(false, Ordering::Release);
    if let Ok(mut drag) = DRAG.lock() {
        *drag = None;
    }
    HELPER_STATE.with(|cell| {
        if let Some(border) = cell.borrow_mut().border.take() {
            unsafe {
                let _ = DestroyWindow(border);
            }
        }
    });
}

fn create_helper_window(hinstance: windows::Win32::Foundation::HINSTANCE) -> Result<HWND, String> {
    unsafe {
        let wc = WNDCLASSW {
            lpfnWndProc: Some(helper_wndproc),
            hInstance: hinstance,
            lpszClassName: HELPER_CLASS,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 && GetLastError().0 != 1410 {
            return Err("注册辅助消息窗口类失败".into());
        }
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            HELPER_CLASS,
            w!("loupe.gmouse"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinstance),
            None,
        )
        .map_err(|e| format!("创建辅助消息窗口失败：{e}"))
    }
}

fn post_helper(msg: u32, wparam: usize, lparam: isize) {
    let raw = HELPER_HWND.load(Ordering::Acquire);
    if raw == 0 {
        return;
    }
    unsafe {
        let _ = PostMessageW(Some(HWND(raw as *mut _)), msg, WPARAM(wparam), LPARAM(lparam));
    }
}

fn win_held() -> bool {
    unsafe { GetAsyncKeyState(VK_LWIN.0 as i32) < 0 || GetAsyncKeyState(VK_RWIN.0 as i32) < 0 }
}

fn is_suppressed_by_game_guard() -> bool {
    let snapshot = match GAME_GUARD.try_lock() {
        Ok(guard) => guard.clone(),
        Err(_) => return false,
    };
    crate::app::game_guard::should_suppress_hotkey(snapshot.pause_on_fullscreen, &snapshot.ignored_processes)
}

/// 门控判定：仅当全局鼠标启用、未进入覆盖层、按住 Win 键且未被游戏免打扰屏蔽时才开始拖拽。
pub(crate) fn should_begin_drag(
    enabled: bool,
    tuning_global_mouse: bool,
    overlay_running: bool,
    win_down: bool,
    game_suppressed: bool,
) -> bool {
    enabled && tuning_global_mouse && !overlay_running && win_down && !game_suppressed
}

/// 两个对角点围出的矩形 `(x, y, w, h)`。
pub(crate) fn rect_of(a: (i32, i32), b: (i32, i32)) -> (i32, i32, i32, i32) {
    (a.0.min(b.0), a.1.min(b.1), (a.0 - b.0).abs(), (a.1 - b.1).abs())
}

fn store_rect((x, y, w, h): (i32, i32, i32, i32)) {
    RECT_X.store(x, Ordering::Relaxed);
    RECT_Y.store(y, Ordering::Relaxed);
    RECT_W.store(w, Ordering::Relaxed);
    RECT_H.store(h, Ordering::Relaxed);
}

fn load_rect() -> (i32, i32, i32, i32) {
    (
        RECT_X.load(Ordering::Relaxed),
        RECT_Y.load(Ordering::Relaxed),
        RECT_W.load(Ordering::Relaxed),
        RECT_H.load(Ordering::Relaxed),
    )
}

fn place_border(border: HWND, rect: (i32, i32, i32, i32), edge: i32) {
    let (x, y, w, h) = rect;
    unsafe {
        let _ = SetWindowPos(
            border,
            Some(HWND_TOPMOST),
            x - edge,
            y - edge,
            w + edge * 2,
            h + edge * 2,
            SWP_NOACTIVATE,
        );
    }
}

unsafe extern "system" fn helper_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_BORDER_START => {
            let generation = wparam.0 as u64;
            if !ACTIVE.load(Ordering::Acquire) || DRAG_GEN.load(Ordering::Acquire) != generation {
                return LRESULT(0);
            }
            let prev = HELPER_STATE.with(|cell| cell.borrow_mut().border.take());
            if let Some(old) = prev {
                unsafe {
                    let _ = DestroyWindow(old);
                }
            }
            let ui = crate::overlay::ui::Ui::resolve(crate::settings::UiScale::Auto);
            let edge = ui.px(2.0);
            let (x, y, w, h) = load_rect();
            let hinstance = unsafe { GetModuleHandleW(None) }.map(|m| m.into()).unwrap_or_default();
            let border = crate::record::border::spawn_border(x, y, w.max(1) as u32, h.max(1) as u32, hinstance, ui);
            // 创建窗口期间如果用户已经松开按键，立即销毁新选框避免残留
            if !ACTIVE.load(Ordering::Acquire) || DRAG_GEN.load(Ordering::Acquire) != generation {
                if let Some(b) = border {
                    unsafe {
                        let _ = DestroyWindow(b);
                    }
                }
                return LRESULT(0);
            }
            HELPER_STATE.with(|cell| {
                let mut state = cell.borrow_mut();
                state.active_gen = generation;
                state.edge = edge;
                state.border = border;
            });
            LRESULT(0)
        }
        WM_BORDER_UPDATE => {
            UPDATE_QUEUED.store(false, Ordering::Release);
            let generation = wparam.0 as u64;
            if !ACTIVE.load(Ordering::Acquire) || DRAG_GEN.load(Ordering::Acquire) != generation {
                return LRESULT(0);
            }
            let target = HELPER_STATE.with(|cell| {
                let state = cell.borrow();
                if state.active_gen == generation {
                    state.border.map(|b| (b, state.edge))
                } else {
                    None
                }
            });
            if let Some((border, edge)) = target {
                place_border(border, load_rect(), edge);
            }
            LRESULT(0)
        }
        WM_BORDER_END => {
            let border = HELPER_STATE.with(|cell| {
                let mut state = cell.borrow_mut();
                state.active_gen = 0;
                state.border.take()
            });
            if let Some(b) = border {
                unsafe {
                    let _ = DestroyWindow(b);
                }
            }
            // Win 键期间没有别的按键时，松开它会弹开始菜单：补一个无含义按键取消开始菜单弹出
            if lparam.0 != 0 {
                unsafe {
                    keybd_event(0xE8, 0, KEYBD_EVENT_FLAGS(0), 0);
                    keybd_event(0xE8, 0, KEYEVENTF_KEYUP, 0);
                }
            }
            LRESULT(0)
        }
        WM_GMOUSE_STOP => {
            let border = HELPER_STATE.with(|cell| {
                let mut state = cell.borrow_mut();
                state.active_gen = 0;
                state.border.take()
            });
            if let Some(b) = border {
                unsafe {
                    let _ = DestroyWindow(b);
                }
            }
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            let border = HELPER_STATE.with(|cell| cell.borrow_mut().border.take());
            if let Some(b) = border {
                unsafe {
                    let _ = DestroyWindow(b);
                }
            }
            unsafe {
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// 低级鼠标钩子回调：禁止执行任何重型 Win32 界面调用，所有选框 UI 均经 `post_helper` 异步处理。
unsafe extern "system" fn on_mouse(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let next = || unsafe { CallNextHookEx(None, code, wparam, lparam) };
    if code != HC_ACTION as i32 {
        return next();
    }
    let msg = wparam.0 as u32;
    let active = ACTIVE.load(Ordering::Acquire);
    if !active && !matches!(msg, WM_LBUTTONDOWN | WM_MBUTTONDOWN | WM_RBUTTONDOWN) {
        return next();
    }
    let pt = unsafe { (*(lparam.0 as *const MSLLHOOKSTRUCT)).pt };
    let at = (pt.x, pt.y);

    if !active {
        let (action, up) = match msg {
            WM_LBUTTONDOWN => (Action::Pin, WM_LBUTTONUP),
            WM_MBUTTONDOWN => (Action::Copy, WM_MBUTTONUP),
            _ => (Action::CopyText, WM_RBUTTONUP),
        };
        // 先判轻量原子与按键，命中 Win+点击时才查询游戏免打扰状态
        if !should_begin_drag(
            ENABLED.load(Ordering::Acquire),
            crate::settings::tuning::get().global_mouse,
            super::OVERLAY_RUNNING.load(Ordering::Acquire),
            win_held(),
            false,
        ) || is_suppressed_by_game_guard()
        {
            return next();
        }
        let generation = DRAG_GEN.fetch_add(1, Ordering::AcqRel) + 1;
        store_rect((at.0, at.1, 1, 1));
        UPDATE_QUEUED.store(false, Ordering::Release);
        if let Ok(mut drag) = DRAG.lock() {
            *drag = Some(Drag {
                generation,
                action,
                up,
                start: at,
            });
            ACTIVE.store(true, Ordering::Release);
        } else {
            return next();
        }
        post_helper(WM_BORDER_START, generation as usize, 0);
        // 吃掉这次按下：底下的窗口不该收到点击
        return LRESULT(1);
    }

    let Ok(mut slot) = DRAG.lock() else {
        return next();
    };
    let Some(drag) = slot.as_ref() else {
        ACTIVE.store(false, Ordering::Release);
        return next();
    };
    // 拖动没有正常收尾（松开的那一下被别的程序吃掉了）时，下一次按键就把它作废，选框不会留在屏幕上
    if matches!(msg, WM_LBUTTONDOWN | WM_MBUTTONDOWN | WM_RBUTTONDOWN) {
        *slot = None;
        drop(slot);
        ACTIVE.store(false, Ordering::Release);
        UPDATE_QUEUED.store(false, Ordering::Release);
        DRAG_GEN.fetch_add(1, Ordering::AcqRel);
        post_helper(WM_BORDER_END, 0, 0);
        return next();
    }
    if msg == WM_MOUSEMOVE {
        let generation = drag.generation;
        let rect = rect_of(drag.start, at);
        drop(slot);
        store_rect(rect);
        if !UPDATE_QUEUED.swap(true, Ordering::AcqRel) {
            post_helper(WM_BORDER_UPDATE, generation as usize, 0);
        }
        return next();
    }
    if msg != drag.up {
        return next();
    }
    let (generation, action, start) = (drag.generation, drag.action, drag.start);
    *slot = None;
    drop(slot);
    ACTIVE.store(false, Ordering::Release);
    UPDATE_QUEUED.store(false, Ordering::Release);
    DRAG_GEN.fetch_add(1, Ordering::AcqRel);
    post_helper(WM_BORDER_END, generation as usize, 1);

    let (x, y, w, h) = rect_of(start, at);
    if w >= MIN_EDGE && h >= MIN_EDGE {
        let main = HWND(MAIN.load(Ordering::Acquire) as *mut _);
        if !main.0.is_null() {
            let item = super::delivery::Delivery::Drag {
                action,
                area: (x, y, w as u32, h as u32),
            };
            if let Err(e) = super::delivery::post(main, item) {
                eprintln!("[loupe] {e}");
            }
        }
    }
    LRESULT(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_is_normalized_whichever_way_the_drag_goes() {
        assert_eq!(rect_of((10, 20), (110, 80)), (10, 20, 100, 60));
        assert_eq!(rect_of((110, 80), (10, 20)), (10, 20, 100, 60));
        assert_eq!(rect_of((-50, 30), (-10, 5)), (-50, 5, 40, 25));
    }

    #[test]
    fn action_round_trips_through_wparam() {
        for action in [Action::Pin, Action::Copy, Action::CopyText] {
            assert_eq!(Action::from_wparam(action as usize), Some(action));
        }
        assert_eq!(Action::from_wparam(0), None);
    }

    #[test]
    fn disabled_and_game_guard_gate_drag_start() {
        assert!(should_begin_drag(true, true, false, true, false));
        assert!(
            !should_begin_drag(false, true, false, true, false),
            "开关关闭时禁止拦截"
        );
        assert!(
            !should_begin_drag(true, false, false, true, false),
            "tuning 关闭时禁止拦截"
        );
        assert!(
            !should_begin_drag(true, true, true, true, false),
            "覆盖层运行中禁止拦截"
        );
        assert!(
            !should_begin_drag(true, true, false, false, false),
            "未按住 Win 键禁止拦截"
        );
        assert!(
            !should_begin_drag(true, true, false, true, true),
            "游戏免打扰触发时必须跳过全局鼠标钩子"
        );

        // 禁用态同步不安装底层钩子，也不拉起工作线程
        set_enabled(HWND::default(), false);
        assert!(!is_installed(), "global_mouse 关闭时不应安装 WH_MOUSE_LL");

        // 游戏免打扰配置快照能正确更新并与 game_guard 快路径协同
        set_game_guard(false, &[]);
        assert!(!is_suppressed_by_game_guard());
        set_game_guard(true, &["cs2.exe".to_string()]);
        let guard = GAME_GUARD.lock().unwrap().clone();
        assert!(guard.pause_on_fullscreen);
        assert!(crate::app::game_guard::matches_ignored_process(
            "CS2.exe",
            &guard.ignored_processes
        ));
        set_game_guard(false, &[]);
    }
}
