// SPDX-License-Identifier: GPL-3.0-only
//! 设置窗口创建与尺寸校正：窗口类注册（含 exe 图标）、光标所在显示器居中、
//! 混合 DPI `WM_DPICHANGED` 响应、上屏 DIB 与离屏 `Pixmap` 复用。
//! 窗口过程见 `super::wndproc`，交互见 `interact`。

use std::mem::size_of;

use tiny_skia::Pixmap;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BitBlt, DeleteDC, DeleteObject, GetDC, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    MonitorFromWindow, ReleaseDC, SRCCOPY,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::PCWSTR;

use crate::app::icon_resource;
use crate::overlay::surface::{convert_rgba_to_bgra, create_dib_surface};
use crate::overlay::ui::Ui;
use crate::settings::{ThemeSetting, UiScale};
use crate::theme::{self, Theme};

use super::controls::W;
use super::{Panel, WINDOW_CLASS};

/// MI-GAN 离线擦除模型后台下载进度/状态变更消息（由下载线程投递至设置面板窗口）。
pub(super) const WM_MIGAN_DOWNLOAD_PROGRESS: u32 = WM_APP + 0x52;

/// 处理 MI-GAN 下载进度/完成通知并平滑重绘面板。
pub(super) fn on_migan_download_progress(hwnd: HWND, panel: &mut Panel) {
    match crate::ocr::inpaint_onnx::download_status() {
        crate::ocr::inpaint_onnx::DownloadStatus::Ready => {
            if crate::ocr::inpaint_onnx::is_runtime_available() {
                panel.show_toast("离线 AI 擦除模型已就绪", true);
            } else {
                panel.show_toast("模型已下载，缺 ONNX Runtime，请运行 install-models.ps1", false);
            }
        }
        crate::ocr::inpaint_onnx::DownloadStatus::Failed(err) => {
            let brief = crate::app::cloud_pill::truncate_notice(&err, 36);
            panel.show_toast(format!("模型下载失败：{brief}"), false);
        }
        _ => {}
    }
    repaint_full(hwnd, panel);
}

/// 按 `UiScale` 与目标显示器 DPI 计算缩放倍率（自动模式走 `dpi / 96.0`，固定倍率保持用户设定）。
pub(super) fn scale_for_dpi(mode: UiScale, dpi: u32) -> f32 {
    match mode.factor() {
        Some(f) => Ui::from_scale(f).scale(),
        None => Ui::from_dpi(dpi).scale(),
    }
}

/// 将外框尺寸 `(outer_w, outer_h)` 居中放入工作区 `work`（超大时贴工作区左上角）。
pub(super) fn center_in_work_area(work: RECT, outer_w: i32, outer_h: i32) -> (i32, i32) {
    let avail_w = (work.right - work.left - outer_w).max(0);
    let avail_h = (work.bottom - work.top - outer_h).max(0);
    (work.left + avail_w / 2, work.top + avail_h / 2)
}

/// 将窗口左上角 `(x, y)` 钳制到所在显示器工作区 `work` 内（超大时贴工作区左上角）。
pub(super) fn clamp_to_work_area(work: RECT, x: i32, y: i32, outer_w: i32, outer_h: i32) -> (i32, i32) {
    let max_x = (work.right - outer_w).max(work.left);
    let max_y = (work.bottom - outer_h).max(work.top);
    (x.clamp(work.left, max_x), y.clamp(work.top, max_y))
}

fn primary_work_area() -> RECT {
    unsafe {
        RECT {
            left: 0,
            top: 0,
            right: GetSystemMetrics(SM_CXSCREEN).max(1),
            bottom: GetSystemMetrics(SM_CYSCREEN).max(1),
        }
    }
}

/// 光标所在显示器的工作区（不含任务栏）；失败时回退主屏尺寸。
fn cursor_work_area() -> RECT {
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_ok() {
            let monitor = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
            if !monitor.0.is_null() {
                let mut info = MONITORINFO {
                    cbSize: size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if GetMonitorInfoW(monitor, &mut info).as_bool() {
                    return info.rcWork;
                }
            }
        }
    }
    primary_work_area()
}

/// 指定窗口当前所在显示器的工作区；失败时回退光标显示器或主屏。
fn window_work_area(hwnd: HWND) -> RECT {
    unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if !monitor.0.is_null() {
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(monitor, &mut info).as_bool() {
                return info.rcWork;
            }
        }
    }
    cursor_work_area()
}

/// 创建设置窗口：按光标所在显示器解析缩放并居中打开，再按实测非客户区校正。
pub(super) fn create_window(hinstance: HINSTANCE, panel: &mut Panel) -> Result<HWND, String> {
    unsafe {
        // 标题栏图标取自 exe 资源（app.ico）；不设则显示系统默认图标
        let icon = LoadIconW(Some(hinstance), icon_resource()).unwrap_or_default();
        let icon_sm = LoadImageW(
            Some(hinstance),
            icon_resource(),
            IMAGE_ICON,
            GetSystemMetrics(SM_CXSMICON),
            GetSystemMetrics(SM_CYSMICON),
            LR_DEFAULTCOLOR,
        )
        .map(|h| HICON(h.0))
        .unwrap_or(icon);
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(super::wndproc),
            hInstance: hinstance,
            hIcon: icon,
            hIconSm: icon_sm,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: Default::default(),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: WINDOW_CLASS,
            ..Default::default()
        };
        if RegisterClassExW(&wc) == 0 {
            // 面板可多次打开：类已注册不算错误
            if windows::Win32::Foundation::GetLastError().0 != 1410 {
                return Err("设置窗口类注册失败".into());
            }
        }

        // 面板与截图覆盖层共用同一套界面缩放：创建前先按光标显示器算好倍率
        panel.scale = Ui::resolve(panel.config.ui_scale).scale();

        // 固定尺寸窗口：标题栏 + 系统菜单 + 最小化（禁调整大小，避免黑边）
        const STYLE: WINDOW_STYLE = WINDOW_STYLE(WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0);
        let (cw, ch) = (panel.content_w(), panel.layout().height);
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: cw,
            bottom: ch,
        };
        let _ = AdjustWindowRectEx(&mut rect, STYLE, false, WINDOW_EX_STYLE(0));
        let (sw, sh) = (rect.right - rect.left, rect.bottom - rect.top);
        let (cx, cy) = center_in_work_area(cursor_work_area(), sw, sh);

        let title: Vec<u16> = crate::brand::SETTINGS_TITLE.encode_utf16().chain([0]).collect();
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            WINDOW_CLASS,
            PCWSTR(title.as_ptr()),
            STYLE,
            cx,
            cy,
            sw,
            sh,
            None,
            None,
            Some(hinstance),
            None,
        )
        .map_err(|e| format!("创建设置窗口失败：{e}"))?;

        panel.fit_window(hwnd);
        Ok(hwnd)
    }
}

/// 同步系统标题栏深/浅色与 Win11 暖色标题栏底色（Win10 上未知属性会静默忽略）。
pub(super) fn apply_dark_titlebar(hwnd: HWND, dark: bool) {
    let value: i32 = i32::from(dark);
    let (caption, text, border) = if dark { theme::DWM_DARK } else { theme::DWM_LIGHT };
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &value as *const i32 as *const core::ffi::c_void,
            size_of::<i32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_CAPTION_COLOR,
            &caption as *const u32 as *const core::ffi::c_void,
            size_of::<u32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_TEXT_COLOR,
            &text as *const u32 as *const core::ffi::c_void,
            size_of::<u32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &border as *const u32 as *const core::ffi::c_void,
            size_of::<u32>() as u32,
        );
    }
}

impl Panel {
    /// 内容区总宽（含 DPI 缩放）。
    pub(super) fn content_w(&self) -> i32 {
        (W as f32 * self.scale) as i32
    }

    /// 导航栏右缘 x 坐标（含 DPI 缩放）。
    pub(super) fn nav_w(&self) -> i32 {
        (super::controls::NAV_W as f32 * self.scale) as i32
    }

    /// 系统主题变化后重新解析调色板（仅「跟随系统」生效）：返回是否需要重绘。
    pub(super) fn refresh_system_theme(&mut self) -> bool {
        if self.config.theme != ThemeSetting::Follow {
            return false;
        }
        let resolved = theme::resolve(ThemeSetting::Follow);
        let next = theme::palette(resolved);
        // 调色板是常量引用：同一主题必为同一地址
        if std::ptr::eq(self.palette, next) {
            return false;
        }
        self.palette = next;
        apply_dark_titlebar(self.hwnd, resolved == Theme::Dark);
        true
    }

    /// 重建上屏 DIB 缓冲（尺寸变更或尚未创建时调用）。
    fn rebuild_dib(&mut self, w: i32, h: i32) -> bool {
        if w <= 0 || h <= 0 {
            return false;
        }
        unsafe {
            if !self.dib_bmp.0.is_null() {
                let _ = DeleteObject(self.dib_bmp.into());
                self.dib_bmp = Default::default();
            }
            if !self.mem_dc.0.is_null() {
                let _ = DeleteDC(self.mem_dc);
                self.mem_dc = Default::default();
            }
        }
        self.dib_bits = std::ptr::null_mut();
        self.dib_size = (0, 0);
        match create_dib_surface(w as u32, h as u32) {
            Ok((dc, bmp, bits)) => {
                self.mem_dc = dc;
                self.dib_bmp = bmp;
                self.dib_bits = bits;
                self.dib_size = (w, h);
                true
            }
            Err(_) => false,
        }
    }

    /// 按当前缩放重建上屏 DIB，并把窗口外框调到「客户区 = 绘制位图」尺寸。
    /// 尺寸未变且 DIB 有效时直接返回；尺寸变更时窗口中心保持不动，并钳制在当前显示器工作区内。
    pub(super) fn fit_window(&mut self, hwnd: HWND) {
        let w = self.content_w();
        let ch = self.layout().height;
        if self.dib_size == (w, ch) && !self.dib_bmp.0.is_null() {
            return;
        }
        if !self.rebuild_dib(w, ch) {
            return;
        }
        unsafe {
            let mut wr = RECT::default();
            let mut cr = RECT::default();
            let _ = GetWindowRect(hwnd, &mut wr);
            let _ = GetClientRect(hwnd, &mut cr);
            // SetWindowPos 的宽高是窗口外框：必须加上非客户区，否则客户区比绘制位图窄、右侧被裁
            let nc_w = (wr.right - wr.left) - (cr.right - cr.left);
            let nc_h = (wr.bottom - wr.top) - (cr.bottom - cr.top);
            let (outer_w, outer_h) = (w + nc_w, ch + nc_h);
            let nx = wr.left + ((cr.right - cr.left) - w) / 2;
            let ny = wr.top + ((cr.bottom - cr.top) - ch) / 2;
            let (nx, ny) = clamp_to_work_area(window_work_area(hwnd), nx, ny, outer_w, outer_h);
            let _ = SetWindowPos(hwnd, None, nx, ny, outer_w, outer_h, SWP_NOZORDER);
        }
    }

    /// 跨显示器拖拽触发 `WM_DPICHANGED`：按新 DPI 重算缩放、应用建议位置、重建 DIB 并重绘。
    pub(super) fn on_dpi_changed(&mut self, hwnd: HWND, wparam: WPARAM, lparam: LPARAM) {
        let hi_dpi = ((wparam.0 >> 16) & 0xFFFF) as u32;
        let dpi = if hi_dpi == 0 { 96 } else { hi_dpi };
        self.scale = scale_for_dpi(self.config.ui_scale, dpi);
        self.hover = None;
        self.nav_hover = None;
        self.tab_hover = None;
        self.select_hover = None;

        // 先应用系统建议的 RECT，使 Windows 更新目标显示器的非客户区（标题栏）度量
        let suggested = (lparam.0 != 0).then(|| unsafe { *(lparam.0 as *const RECT) });
        if let Some(sug) = suggested {
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    sug.left,
                    sug.top,
                    sug.right - sug.left,
                    sug.bottom - sug.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }

        let w = self.content_w();
        let ch = self.layout().height;
        if !self.rebuild_dib(w, ch) {
            return;
        }
        unsafe {
            let mut wr = RECT::default();
            let mut cr = RECT::default();
            let _ = GetWindowRect(hwnd, &mut wr);
            let _ = GetClientRect(hwnd, &mut cr);
            let nc_w = (wr.right - wr.left) - (cr.right - cr.left);
            let nc_h = (wr.bottom - wr.top) - (cr.bottom - cr.top);
            let (outer_w, outer_h) = (w + nc_w, ch + nc_h);
            let (tx, ty) = suggested.map_or((wr.left, wr.top), |r| (r.left, r.top));
            let (nx, ny) = clamp_to_work_area(window_work_area(hwnd), tx, ty, outer_w, outer_h);
            let _ = SetWindowPos(hwnd, None, nx, ny, outer_w, outer_h, SWP_NOZORDER | SWP_NOACTIVATE);
        }
        repaint_full(hwnd, self);
    }

    /// 复用离屏 `Pixmap` 渲染当前面板：尺寸不变时零重分配，仅清屏后绘制。
    pub(super) fn render_into_backing(&mut self) -> Option<(i32, i32)> {
        let layout = self.layout();
        let pw = (W as f32 * self.scale) as u32;
        let ph = layout.height as u32;
        if pw == 0 || ph == 0 {
            return None;
        }
        let needs_alloc = self
            .backing
            .as_ref()
            .is_none_or(|pm| pm.width() != pw || pm.height() != ph);
        if needs_alloc {
            self.backing = Pixmap::new(pw, ph);
        }
        let mut pixmap = self.backing.take()?;
        pixmap.data_mut().fill(0);
        super::draw::render(&mut pixmap, self, &layout);
        let dims = (pixmap.width() as i32, pixmap.height() as i32);
        self.backing = Some(pixmap);
        Some(dims)
    }
}

/// 从窗口句柄取回面板状态（`GWLP_USERDATA` 里存的是 `Box::into_raw` 的指针）。
pub(super) fn app_from(hwnd: HWND) -> Option<&'static mut Panel> {
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
        if ptr == 0 {
            None
        } else {
            Some(&mut *(ptr as *mut Panel))
        }
    }
}

/// 全量重绘：复用离屏 `Pixmap` 绘制 -> RGBA->BGRA -> BitBlt 上屏。
pub(super) fn repaint_full(hwnd: HWND, panel: &mut Panel) {
    let Some((w, h)) = panel.render_into_backing() else {
        return;
    };
    let Some(pixmap) = panel.backing.as_ref() else {
        return;
    };
    if panel.dib_bits.is_null() || panel.dib_size != (w, h) {
        return;
    }
    convert_rgba_to_bgra(pixmap.data(), panel.dib_bits as usize, w, 0, 0, w, h, 1);
    unsafe {
        let hdc = GetDC(Some(hwnd));
        if hdc.0.is_null() {
            return;
        }
        let _ = BitBlt(hdc, 0, 0, w, h, Some(panel.mem_dc), 0, 0, SRCCOPY);
        let _ = ReleaseDC(Some(hwnd), hdc);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::panel::controls::Section;

    #[test]
    fn scale_for_dpi_respects_auto_and_fixed_modes() {
        assert_eq!(scale_for_dpi(UiScale::Auto, 96), 1.0);
        assert_eq!(scale_for_dpi(UiScale::Auto, 120), 1.25);
        assert_eq!(scale_for_dpi(UiScale::Auto, 144), 1.5);
        assert_eq!(scale_for_dpi(UiScale::Auto, 192), 2.0);
        // 固定倍率不受显示器 DPI 改变影响
        assert_eq!(scale_for_dpi(UiScale::P125, 192), 1.25);
        assert_eq!(scale_for_dpi(UiScale::P175, 96), 1.75);
    }

    #[test]
    fn center_and_clamp_handle_secondary_monitor_origins() {
        // 副屏位于主屏左侧（负坐标）
        let left_monitor = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1040,
        };
        assert_eq!(center_in_work_area(left_monitor, 800, 600), (-1360, 220));
        // 越界坐标钳回副屏工作区内
        assert_eq!(clamp_to_work_area(left_monitor, -2200, -50, 800, 600), (-1920, 0));
        assert_eq!(clamp_to_work_area(left_monitor, 100, 800, 800, 600), (-800, 440));
        // 窗口比工作区还大时贴工作区左上角
        assert_eq!(clamp_to_work_area(left_monitor, -100, 100, 2400, 1400), (-1920, 0));
    }

    #[test]
    fn backing_pixmap_is_reused_when_size_is_unchanged_and_reallocated_on_scale_change() {
        let mut panel = Panel::for_test(Section::General, Theme::Light);
        assert!(panel.backing.is_none());
        let dims1 = panel.render_into_backing().expect("首次渲染");
        let ptr1 = panel.backing.as_ref().unwrap().data().as_ptr();
        let dims2 = panel.render_into_backing().expect("同尺寸复用");
        let ptr2 = panel.backing.as_ref().unwrap().data().as_ptr();
        assert_eq!(dims1, dims2);
        assert_eq!(ptr1, ptr2, "同尺寸重绘应直接复用 Pixmap 缓冲");

        // 切换缩放后应按新尺寸重分配
        panel.scale = 1.5;
        let dims3 = panel.render_into_backing().expect("缩放后渲染");
        assert!(dims3.0 > dims1.0 && dims3.1 > dims1.1);
        let pm3 = panel.backing.as_ref().unwrap();
        assert_eq!((pm3.width() as i32, pm3.height() as i32), dims3);
    }
}
