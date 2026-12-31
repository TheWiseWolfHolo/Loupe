// SPDX-License-Identifier: GPL-3.0-only
//! 设置面板：自绘设置窗口（tiny-skia 绘制 + DirectWrite 文字）。
//! 布局为左侧分类导航 + 右侧内容区；主线程模态运行，交互只改工作副本 `config`，
//! 关闭时经 `App::apply_panel_config` 统一写回、保存并重注册热键；
//! 主题与开机自启即时生效（面板自身重绘 + schtasks 调用）。
//! 窗口尺寸固定为横向矩形（宽 > 高），切换分类页不改变窗口大小。

mod controls;
mod copyinfo;
mod draw;
mod editkeys;
mod interact;
mod keycap;
mod link;
mod multiline;
mod nav_icons;
// 离屏渲染测试：只在测试构建里编译
#[cfg(test)]
mod render_tests;
mod savepage;
mod segmented;
mod textbox;
mod theme_watch;
mod toolbar_page;
mod tuning_page;
mod update;
mod widgets;
mod window;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, DeleteDC, DeleteObject, EndPaint, HBITMAP, HDC, InvalidateRect, PAINTSTRUCT, ScreenToClient,
    UpdateWindow,
};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::Ime::HIMC;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_SNAPSHOT,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use crate::app::{App, message_box};
use crate::theme::{self, Palette};

use controls::{RowId, Section};

const WINDOW_CLASS: PCWSTR = w!("loupe.settings");

/// 面板运行时状态。
pub struct Panel {
    pub palette: &'static Palette,
    /// 工作副本（关闭时写回）。
    pub config: crate::settings::Config,
    /// 界面缩放系数（与截图覆盖层同一套）：改设置时立即重算并重排窗口，
    /// 面板自身当场就能反映新倍率。
    pub scale: f32,
    /// 内容区悬停行下标。
    pub hover: Option<usize>,
    /// 导航栏悬停分类。
    pub nav_hover: Option<Section>,
    /// 当前分类页。
    pub section: Section,
    /// 「模型」页当前子页签。
    pub ai_tab: controls::AiTab,
    /// 「模型」页悬停子页签。
    pub tab_hover: Option<controls::AiTab>,
    /// 「提示词」子页签当前选中的提示词槽位。
    pub prompt_slot: controls::PromptSlot,
    /// 多行提示词编辑器的纵向滚动偏移（物理像素）。
    pub(super) prompt_scroll: f32,
    /// 正在捕获的热键。
    pub capturing: Option<RowId>,
    /// 当前键盘焦点所在控件（Tab / 方向键导航时绘制暖陶土焦点环）。
    pub focused: Option<RowId>,
    /// 系统是否开启「使用 PrintScreen 打开截图工具」（`HKCU\Control Panel\Keyboard\PrintScreenKeyForSnippingEnabled == 1`）。
    pub(super) printscreen_snipping: bool,
    /// 面板窗口句柄（IME 关联操作用）。
    pub(super) hwnd: HWND,
    /// 主程序窗口句柄（更新完成后需要通知它退出）。
    pub(super) main_hwnd: HWND,
    /// 捕获期间的 IME 上下文（禁输入法，防止按键被 IME 改写为 0xE5 之类的键码）。
    pub(super) ime_old: HIMC,
    /// 开机自启真实状态（注册表启动项是否存在）。
    pub autostart_on: bool,
    /// 资源管理器图片右键菜单真实状态（HKCU 注册表项是否存在）。
    pub shell_menu_on: bool,
    /// 配置有改动、待立即应用（热键/主题即时生效，不等面板关闭）。
    pub(super) config_dirty: bool,
    /// 本轮改动是否来自用户显式导入完整配置（为 true 时连同运行时记忆字段一并覆写，不静默回退旧值）。
    pub(super) config_imported: bool,
    /// 底部轻通知文案（复制诊断信息等）与成功标记。
    pub(super) toast: Option<String>,
    pub(super) toast_ok: bool,
    /// 路径模板的输入态：`Some` 时面板吃掉字符与方向键。
    pub(super) editing: Option<textbox::Editing>,
    /// 「变量说明」浮层是否展开。
    pub(super) var_help: bool,
    /// 展开中的下拉列表：`格式` / `如果文件存在`。
    /// 有值时点击**只**用于选选项或关闭，绝不穿透到其它控件。
    pub(super) open_select: Option<controls::RowId>,
    /// 下拉列表的悬停项下标。
    pub(super) select_hover: Option<usize>,
    /// 预览用的时间样本：只在打开面板时采样一次，不随重绘重算。
    pub(super) preview_time: crate::output::quick::TimeParts,
    /// 复用的离屏渲染画布（同尺寸重绘零分配）。
    pub(super) backing: Option<tiny_skia::Pixmap>,
    /// 当前上屏 DIB 尺寸（像素）。
    pub(super) dib_size: (i32, i32),
    /// 悬停离开跟踪是否已挂载（用于 `WM_MOUSELEAVE` 清理悬停态）。
    pub(super) tracking_leave: bool,
    /// 上屏缓冲（DIB section）。
    pub(super) dib_bmp: HBITMAP,
    pub(super) mem_dc: HDC,
    pub(super) dib_bits: *mut u8,
}

impl Panel {
    /// 当前页的布局（含「模型」页子页签、云端 OCR 引擎与 PrintScreen 接管警告）：
    /// 绘制、命中、高度全走这一份，避免画的是 A 组、点的是 B 组的错位。
    pub(super) fn layout(&self) -> controls::Layout {
        let printscreen_after = keycap::should_show_printscreen_hint(&self.config, self.printscreen_snipping)
            .then(|| keycap::bound_printscreen_row(&self.config))
            .flatten();
        controls::layout_for_panel(
            self.section,
            self.scale,
            self.ai_tab,
            self.config.cloud_ocr.engine,
            printscreen_after,
        )
    }

    /// 立即把模型接口与云端 OCR 配置同步到运行时缓存。
    pub(super) fn sync_ai_config(&self) {
        crate::translate::set_config(&self.config.translate);
        crate::translate::set_cloud_ocr_config(&self.config.cloud_ocr);
    }

    /// 展示底部轻通知并挂一次性自动收起定时器（零常驻轮询）。
    pub(super) fn show_toast(&mut self, msg: impl Into<String>, ok: bool) {
        self.toast = Some(msg.into());
        self.toast_ok = ok;
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = SetTimer(
                    Some(self.hwnd),
                    copyinfo::TIMER_ID,
                    copyinfo::HOLD.as_millis() as u32,
                    None,
                );
            }
        }
    }

    /// 测试用：不依赖窗口的 `Panel`（离屏渲染与控件逻辑的用例共用）。
    #[cfg(test)]
    pub(super) fn for_test(section: Section, theme: theme::Theme) -> Panel {
        Panel {
            palette: theme::palette(theme),
            config: crate::settings::Config::default(),
            scale: 1.0,
            hover: None,
            nav_hover: None,
            section,
            ai_tab: controls::AiTab::Model,
            tab_hover: None,
            prompt_slot: controls::PromptSlot::Translate,
            prompt_scroll: 0.0,
            capturing: None,
            focused: None,
            printscreen_snipping: false,
            hwnd: HWND::default(),
            main_hwnd: HWND::default(),
            ime_old: HIMC(std::ptr::null_mut()),
            autostart_on: false,
            shell_menu_on: false,
            config_dirty: false,
            config_imported: false,
            toast: None,
            toast_ok: true,
            editing: None,
            var_help: false,
            open_select: None,
            select_hover: None,
            preview_time: crate::output::quick::TimeParts::now(),
            backing: None,
            dib_size: (0, 0),
            tracking_leave: false,
            dib_bmp: Default::default(),
            mem_dc: Default::default(),
            dib_bits: std::ptr::null_mut(),
        }
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        unsafe {
            if !self.dib_bmp.0.is_null() {
                let _ = DeleteObject(self.dib_bmp.into());
            }
            if !self.mem_dc.0.is_null() {
                let _ = DeleteDC(self.mem_dc);
            }
        }
    }
}

/// 打开设置面板（主线程模态，阻塞到窗口关闭）。
pub fn run(app: &mut App) {
    let hinstance = app.hinstance;
    let mut cfg = app.config.clone();
    let live_tuning = crate::settings::tuning::get();
    cfg.tuning.ocr_primary_action = live_tuning.ocr_primary_action;
    cfg.tuning.ocr_copy_mode = live_tuning.ocr_copy_mode;
    let mut panel = Panel {
        palette: theme::palette(theme::resolve(cfg.theme)),
        config: cfg,
        scale: 1.0,
        hover: None,
        nav_hover: None,
        section: Section::General,
        ai_tab: controls::AiTab::Model,
        tab_hover: None,
        prompt_slot: controls::PromptSlot::Translate,
        prompt_scroll: 0.0,
        capturing: None,
        focused: None,
        printscreen_snipping: keycap::query_printscreen_snipping_enabled(),
        hwnd: HWND::default(),
        main_hwnd: app.hwnd,
        ime_old: HIMC(std::ptr::null_mut()),
        // 自启与右键菜单开关显示注册表真实状态，而非配置猜测
        autostart_on: crate::app::autostart::autostart_enabled(),
        shell_menu_on: crate::app::shell_menu::is_installed(),
        config_dirty: false,
        config_imported: false,
        toast: None,
        toast_ok: true,
        editing: None,
        var_help: false,
        open_select: None,
        select_hover: None,
        preview_time: crate::output::quick::TimeParts::now(),
        backing: None,
        dib_size: (0, 0),
        tracking_leave: false,
        dib_bmp: Default::default(),
        mem_dc: Default::default(),
        dib_bits: std::ptr::null_mut(),
    };

    let hwnd = match window::create_window(hinstance, &mut panel) {
        Ok(h) => h,
        Err(e) => {
            message_box(None, &e, MB_OK | MB_ICONERROR);
            return;
        }
    };
    panel.hwnd = hwnd;
    crate::update::notify::register(hwnd);
    // 系统深/浅色切换时刷新面板配色：注册表通知线程，drop 即停
    let _theme_watch = theme_watch::ThemeWatch::spawn(hwnd);
    // 标题栏由 DWM 绘制：创建后先按当前主题着色（切换主题时在 `set_theme` 里更新）
    window::apply_dark_titlebar(hwnd, theme::resolve(panel.config.theme) == theme::Theme::Dark);
    let raw = Box::into_raw(Box::new(panel));
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
        let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW);
        let _ = InvalidateRect(Some(hwnd), None, false);
        let _ = UpdateWindow(hwnd);
    }

    // 面板消息循环：WM_DESTROY 时 wndproc 调 PostQuitMessage(0) 结束。
    // 每轮检查 config_dirty：热键/主题改动立即写回应用（不等关闭），
    // 避免面板开着时旧热键仍生效、新热键无反应的困惑。
    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 != 0 {
            let record_before = app.config.record;
            let _ = TranslateMessage(&msg);
            let _ = DispatchMessageW(&msg);
            let p = &mut *raw;
            if !p.config_dirty && app.config.record != record_before {
                p.config.record = app.config.record;
            }
            if p.config_dirty {
                p.config_dirty = false;
                let imported = std::mem::take(&mut p.config_imported);
                let cfg = p.config.clone();
                if imported {
                    app.apply_imported_config(&cfg);
                } else {
                    app.apply_panel_config(&cfg);
                }
            }
        }
    }

    // 先清零用户数据指针再释放，防止尾随 DestroyWindow 触发重入解引用。
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
    }
    let panel = unsafe { Box::from_raw(raw) };
    // 兜底：恢复输入法 + 最后同步一次配置（如改完直接关窗）
    let mut panel = panel;
    panel.restore_ime();
    // 关面板时正在编辑路径模板：先把输入内容写回工作副本，
    // 否则用户敲完直接按 Alt+F4 关窗会丢掉刚改的模板
    textbox::commit(&mut panel);
    app.apply_panel_config(&panel.config);
    crate::update::notify::unregister();
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

/// 把已打开的面板窗口还原并置前（托盘再点一次 / 右键菜单「设置」）。
///
/// 面板是主线程上的模态泵（`run` 阻塞到窗口关闭），已打开时再调 `run` 会多开一个窗口，
/// 所以只能激活现有的那个。调用方与面板同线程（主窗口过程里调），这里直接操作窗口即可。
pub fn focus_existing() {
    unsafe {
        let Ok(hwnd) = FindWindowW(WINDOW_CLASS, None) else {
            return;
        };
        // 最小化时要先还原，否则 SetForegroundWindow 只改任务栏状态、窗口还是收着的
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
}

/// 创建设置窗口：初始按 scale=1 粗建，创建后按真实 DPI 校正。
unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    // 窗口销毁（DestroyWindow 同步发送）：必须 PostQuitMessage 结束面板消息循环，
    // 否则面板线程/主线程永久阻塞在 GetMessageW（见覆盖层同款修复）。
    if msg == WM_DESTROY {
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            PostQuitMessage(0);
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
    }
    let Some(panel) = window::app_from(hwnd) else {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };
    // 路径模板输入态：字符 / 编辑键 / IME 消息全给输入框，
    // 命中即重绘并吞掉（不再进热键捕获或默认处理）
    if editkeys::on_message(panel, msg, wparam.0, lparam.0) {
        window::repaint_full(hwnd, panel);
        return LRESULT(0);
    }
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            unsafe {
                let _ = BeginPaint(hwnd, &mut ps);
            }
            window::repaint_full(hwnd, panel);
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        // 「我要反馈」的通知到点：收起（不打开页面，一次性定时器）
        WM_TIMER if wparam.0 == copyinfo::TIMER_ID => {
            copyinfo::on_timer(hwnd);
            LRESULT(0)
        }
        // 后台更新线程的状态变更：只重绘，状态从 `update::state` 现读
        crate::update::notify::WM_UPDATE_STATE => {
            window::repaint_full(hwnd, panel);
            LRESULT(0)
        }
        // MI-GAN 离线擦除模型后台下载进度/结果刷新
        window::WM_MIGAN_DOWNLOAD_PROGRESS => {
            window::on_migan_download_progress(hwnd, panel);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if !panel.tracking_leave {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                if unsafe { TrackMouseEvent(&mut tme) }.is_ok() {
                    panel.tracking_leave = true;
                }
            }
            let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
            let (nav_hover, hover) = panel.hover_at(x, y);
            // 下拉列表展开时行悬停无意义（改跟选项悬停，否则下层行会跟着亮）。
            // **比较也要用过滤后的值**：否则面板里存的是 `None`、每次比到 `Some(..)` 都算「变了」，
            // 鼠标在行上滑一次就全量重绘一次。
            let hover = if panel.open_select.is_some() { None } else { hover };
            let tab_hover = if panel.open_select.is_some() || copyinfo::is_over(panel, x, y) {
                None
            } else {
                panel.hit_tab(x, y)
            };
            let select_hover = if panel.open_select.is_some() {
                savepage::list_hover_at(panel, &panel.layout(), x, y)
            } else {
                None
            };
            // 输入框里按着鼠标拖：选中文字（MK_LBUTTON = 1）
            let dragged = textbox::drag(panel, x, y, wparam.0 & 1 != 0);
            if dragged
                || nav_hover != panel.nav_hover
                || hover != panel.hover
                || tab_hover != panel.tab_hover
                || select_hover != panel.select_hover
            {
                panel.nav_hover = nav_hover;
                panel.hover = hover;
                panel.tab_hover = tab_hover;
                panel.select_hover = select_hover;
                window::repaint_full(hwnd, panel);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            panel.tracking_leave = false;
            if panel.nav_hover.is_some()
                || panel.hover.is_some()
                || panel.tab_hover.is_some()
                || panel.select_hover.is_some()
            {
                panel.nav_hover = None;
                panel.hover = None;
                panel.tab_hover = None;
                panel.select_hover = None;
                window::repaint_full(hwnd, panel);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let mut pt = POINT {
                x: (lparam.0 & 0xFFFF) as u16 as i16 as i32,
                y: ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32,
            };
            unsafe {
                let _ = ScreenToClient(hwnd, &mut pt);
            }
            let delta = ((wparam.0 >> 16) as u16 as i16) as f32 / 120.0;
            if multiline::on_wheel(panel, pt.x, pt.y, delta) {
                window::repaint_full(hwnd, panel);
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
            panel.on_click(x, y);
            if panel.editing.as_ref().is_some_and(|e| e.dragging()) {
                unsafe {
                    SetCapture(hwnd);
                }
            }
            panel.fit_window(hwnd);
            window::repaint_full(hwnd, panel);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if let Some(e) = panel.editing.as_mut() {
                e.stop_drag();
            }
            if unsafe { GetCapture() } == hwnd {
                let _ = unsafe { ReleaseCapture() };
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            if let Some(e) = panel.editing.as_mut() {
                e.stop_drag();
            }
            LRESULT(0)
        }
        // PrintScreen（VK_SNAPSHOT）系统只派发松键消息、不派发按下消息，
        // 只监听 WM_KEYDOWN 会导致「点键帽后按 PrtScn 无反应」（#67）
        WM_SYSKEYUP | WM_KEYUP if (wparam.0 as u32) == VK_SNAPSHOT.0 as u32 && panel.capturing.is_some() => {
            panel.on_key(VK_SNAPSHOT.0 as u32);
            if panel.capturing.is_none() {
                window::repaint_full(hwnd, panel);
            }
            LRESULT(0)
        }
        // 鼠标键也能当热键：仅在捕获态接收，非捕获态交默认处理
        WM_MBUTTONDOWN | WM_XBUTTONDOWN if panel.capturing.is_some() => {
            if let Some(vk) = crate::app::mouse::message_vk(msg, wparam.0) {
                panel.on_key(vk);
                window::repaint_full(hwnd, panel);
            }
            LRESULT(1) // XBUTTON 已处理，TRUE 阻止继续分发
        }
        WM_DPICHANGED => {
            panel.on_dpi_changed(hwnd, wparam, lparam);
            LRESULT(0)
        }
        WM_SYSKEYDOWN | WM_KEYDOWN => {
            let vk = wparam.0 as u32;
            // WM_SYSKEYDOWN：Alt 组合键走系统键路径，仅在热键捕获态接管（否则放行 Alt+F4 等系统键）
            if panel.capturing.is_some() {
                panel.on_key(vk);
                if panel.capturing.is_none() {
                    window::repaint_full(hwnd, panel);
                }
                return LRESULT(0);
            }
            if msg == WM_KEYDOWN && panel.on_nav_key_live(vk) {
                panel.fit_window(hwnd);
                window::repaint_full(hwnd, panel);
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        // 系统深/浅色与辅助功能切换：「跟随系统」重解析调色板，并同步刷新 PrintScreen 接管状态。
        WM_SETTINGCHANGE => {
            let mut need_repaint = crate::theme::is_theme_change(lparam.0 as usize) && panel.refresh_system_theme();
            let snipping = keycap::query_printscreen_snipping_enabled();
            if snipping != panel.printscreen_snipping {
                panel.printscreen_snipping = snipping;
                need_repaint = true;
            }
            if need_repaint {
                window::repaint_full(hwnd, panel);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        theme_watch::WM_THEME_CHANGED => {
            if panel.refresh_system_theme() {
                window::repaint_full(hwnd, panel);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
