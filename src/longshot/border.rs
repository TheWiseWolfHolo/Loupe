// SPDX-License-Identifier: GPL-3.0-only
//! 长截图视口边框：
//! - 常规滚动模式：`WS_EX_TRANSPARENT` 鼠标穿透 + 2px 暖陶土高亮框（内部全透明）。
//! - 交互式选区编辑模式：移除 `WS_EX_TRANSPARENT`，内部铺 18/255 极低透明度暖色调命中层，
//!   四边四角绘制 8 个暖陶土抓手，拖内部平移、拖边角缩放（最小 80x80），滚轮确认。
//!
//! 两种模式均使用 `UpdateLayeredWindow` (`ULW_ALPHA`) 上屏并始终保留 `WDA_EXCLUDEFROMCAPTURE`，
//! 切换与拖拽缩放均无闪烁，也不会被截进长截图。

use tiny_skia::{Pixmap, Rect, Stroke, Transform};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteDC, DeleteObject, HBITMAP, HDC};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

use crate::editor::Point;
use crate::overlay::geometry::SelRect;
use crate::overlay::shape::{paint_of, rounded_path, rounded_rect};
use crate::overlay::surface::create_dib_surface;
use crate::overlay::ui::Ui;
use crate::render::text as dwrite;
use crate::theme::Palette;

use super::present::{premul_bgra, present_at};

/// 窗口类名。
const CLASS: windows::core::PCWSTR = w!("loupe.longshot.border");
/// 边框厚度基准值（像素，经 `Ui` 缩放）。
const EDGE_BASE: f32 = 2.0;
/// 窗口相对视口四边外扩留白（容纳外框线与 8 个边角抓手而不被裁切）。
const PAD_BASE: f32 = 8.0;
/// 调整选区时允许的最小宽高（物理像素）。
pub const MIN_REGION_SIZE: i32 = 80;
/// 鼠标移出通知（与 `events.rs` 一致，避免引入多余 feature）。
const WM_MOUSELEAVE: u32 = 0x02A3;

/// 边框窗口向主状态条发送的自定义消息：拖拽选区实时变更。
pub(super) const WM_APP_REGION_LIVE: u32 = WM_APP + 10;
/// 边框窗口向主状态条发送的自定义消息：编辑态下滚动滚轮确认并退出编辑。
pub(super) const WM_APP_REGION_COMMIT: u32 = WM_APP + 11;

/// 选区编辑态下的 9 个交互区域（内部平移 + 8 个边角抓手）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegionHandle {
    Move,
    TopLeft,
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
}

/// 平移选区并钳位在虚拟屏幕内。
pub fn clamp_move(vp: SelRect, dx: i32, dy: i32, screen: SelRect) -> SelRect {
    let max_x = (screen.x + screen.w - vp.w).max(screen.x);
    let max_y = (screen.y + screen.h - vp.h).max(screen.y);
    SelRect {
        x: (vp.x + dx).clamp(screen.x, max_x),
        y: (vp.y + dy).clamp(screen.y, max_y),
        w: vp.w,
        h: vp.h,
    }
}

/// 方向键微调选区位置并钳位在虚拟屏幕内。
pub fn nudge_rect(vp: SelRect, dx: i32, dy: i32, screen: SelRect) -> SelRect {
    clamp_move(vp, dx, dy, screen)
}

/// 按指定抓手与位移计算新选区，保持最小尺寸 `80x80` 并钳位在虚拟屏幕内。
pub fn apply_handle_drag(orig: SelRect, handle: RegionHandle, dx: i32, dy: i32, screen: SelRect) -> SelRect {
    if handle == RegionHandle::Move {
        return clamp_move(orig, dx, dy, screen);
    }
    let sx0 = screen.x;
    let sy0 = screen.y;
    let sx1 = screen.x + screen.w;
    let sy1 = screen.y + screen.h;
    let mut left = orig.x;
    let mut top = orig.y;
    let mut right = orig.x + orig.w;
    let mut bottom = orig.y + orig.h;

    match handle {
        RegionHandle::TopLeft | RegionHandle::Left | RegionHandle::BottomLeft => {
            let max_left = (right - MIN_REGION_SIZE).max(sx0);
            left = (orig.x + dx).clamp(sx0, max_left);
        }
        RegionHandle::TopRight | RegionHandle::Right | RegionHandle::BottomRight => {
            let min_right = (left + MIN_REGION_SIZE).min(sx1);
            right = (orig.x + orig.w + dx).clamp(min_right, sx1);
        }
        RegionHandle::Top | RegionHandle::Bottom | RegionHandle::Move => {}
    }

    match handle {
        RegionHandle::TopLeft | RegionHandle::Top | RegionHandle::TopRight => {
            let max_top = (bottom - MIN_REGION_SIZE).max(sy0);
            top = (orig.y + dy).clamp(sy0, max_top);
        }
        RegionHandle::BottomLeft | RegionHandle::Bottom | RegionHandle::BottomRight => {
            let min_bottom = (top + MIN_REGION_SIZE).min(sy1);
            bottom = (orig.y + orig.h + dy).clamp(min_bottom, sy1);
        }
        RegionHandle::Left | RegionHandle::Right | RegionHandle::Move => {}
    }

    SelRect {
        x: left,
        y: top,
        w: (right - left).max(1),
        h: (bottom - top).max(1),
    }
}

/// 命中测试：优先检测 4 个角抓手，再检测 4 条边，最后检测选区内部平移。
/// `vp_local` 与 `(mx, my)` 均为边框窗口客户区坐标。
pub fn hit_test_handle(vp_local: SelRect, mx: i32, my: i32, ui: Ui) -> Option<RegionHandle> {
    let corner_r = ui.px(10.0).max(8);
    let edge_r = ui.px(7.0).max(6);
    let x0 = vp_local.x;
    let y0 = vp_local.y;
    let x1 = vp_local.x + vp_local.w;
    let y1 = vp_local.y + vp_local.h;

    let near = |px: i32, py: i32, r: i32| (mx - px).abs() <= r && (my - py).abs() <= r;
    if near(x0, y0, corner_r) {
        return Some(RegionHandle::TopLeft);
    }
    if near(x1, y0, corner_r) {
        return Some(RegionHandle::TopRight);
    }
    if near(x0, y1, corner_r) {
        return Some(RegionHandle::BottomLeft);
    }
    if near(x1, y1, corner_r) {
        return Some(RegionHandle::BottomRight);
    }
    if mx >= x0 - edge_r && mx <= x1 + edge_r && (my - y0).abs() <= edge_r {
        return Some(RegionHandle::Top);
    }
    if mx >= x0 - edge_r && mx <= x1 + edge_r && (my - y1).abs() <= edge_r {
        return Some(RegionHandle::Bottom);
    }
    if my >= y0 - edge_r && my <= y1 + edge_r && (mx - x0).abs() <= edge_r {
        return Some(RegionHandle::Left);
    }
    if my >= y0 - edge_r && my <= y1 + edge_r && (mx - x1).abs() <= edge_r {
        return Some(RegionHandle::Right);
    }
    if mx >= x0 && mx <= x1 && my >= y0 && my <= y1 {
        return Some(RegionHandle::Move);
    }
    None
}

struct DragState {
    handle: RegionHandle,
    start_screen: (i32, i32),
    orig_vp: SelRect,
}

struct BorderState {
    hwnd: HWND,
    owner_hwnd: HWND,
    vp: SelRect,
    editing: bool,
    ui: Ui,
    palette: &'static Palette,
    pad: i32,
    edge: i32,
    hover: Option<RegionHandle>,
    drag: Option<DragState>,
    mem_dc: HDC,
    dib_bmp: HBITMAP,
    dib_bits: *mut u8,
    dib_w: i32,
    dib_h: i32,
}

impl BorderState {
    fn vp_local(&self) -> SelRect {
        SelRect {
            x: self.pad,
            y: self.pad,
            w: self.vp.w,
            h: self.vp.h,
        }
    }

    fn ensure_dib(&mut self, w: i32, h: i32) -> bool {
        if w <= 0 || h <= 0 {
            return false;
        }
        if self.dib_w == w && self.dib_h == h && !self.dib_bits.is_null() {
            return true;
        }
        let Ok((dc, bmp, bits)) = create_dib_surface(w as u32, h as u32) else {
            return false;
        };
        unsafe {
            if !self.dib_bmp.0.is_null() {
                let _ = DeleteObject(self.dib_bmp.into());
            }
            if !self.mem_dc.0.is_null() {
                let _ = DeleteDC(self.mem_dc);
            }
        }
        self.mem_dc = dc;
        self.dib_bmp = bmp;
        self.dib_bits = bits;
        self.dib_w = w;
        self.dib_h = h;
        true
    }

    fn render_and_present(&mut self) {
        let win_x = self.vp.x - self.pad;
        let win_y = self.vp.y - self.pad;
        let win_w = self.vp.w + self.pad * 2;
        let win_h = self.vp.h + self.pad * 2;
        if !self.ensure_dib(win_w, win_h) {
            return;
        }
        let Some(mut pixmap) = Pixmap::new(win_w as u32, win_h as u32) else {
            return;
        };
        let active_handle = self.drag.as_ref().map(|d| d.handle).or(self.hover);
        render_border(
            &mut pixmap,
            self.vp_local(),
            self.vp,
            self.edge,
            self.editing,
            active_handle,
            self.ui,
            self.palette,
        );
        let bgra = premul_bgra(pixmap.data());
        unsafe {
            std::ptr::copy_nonoverlapping(bgra.as_ptr(), self.dib_bits, bgra.len());
            present_at(self.hwnd, self.mem_dc, win_x, win_y, win_w, win_h);
        }
    }
}

/// 视口边框窗口句柄包装：拥有分层 DIB 缓冲与交互状态，退出时自动销毁。
pub struct Border {
    state: Box<BorderState>,
}

impl Border {
    /// 在视口四周创建边框窗口（默认透明点击穿透模式）。
    pub fn spawn(vp: SelRect, hinstance: HINSTANCE, palette: &'static Palette, ui: Ui) -> Option<Self> {
        let pad = ui.px(PAD_BASE).max(6);
        let edge = ui.px(EDGE_BASE).max(2);
        let win_x = vp.x - pad;
        let win_y = vp.y - pad;
        let win_w = vp.w + pad * 2;
        let win_h = vp.h + pad * 2;
        let (mem_dc, dib_bmp, dib_bits) = create_dib_surface(win_w as u32, win_h as u32).ok()?;
        unsafe {
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(wndproc),
                hInstance: hinstance,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
                CLASS,
                w!("长截图边框"),
                WS_POPUP,
                win_x,
                win_y,
                win_w,
                win_h,
                None,
                None,
                Some(hinstance),
                None,
            )
            .ok()?;
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
            let mut state = Box::new(BorderState {
                hwnd,
                owner_hwnd: HWND::default(),
                vp,
                editing: false,
                ui,
                palette,
                pad,
                edge,
                hover: None,
                drag: None,
                mem_dc,
                dib_bmp,
                dib_bits,
                dib_w: win_w,
                dib_h: win_h,
            });
            let ptr = (&mut *state as *mut BorderState) as isize;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr);
            state.render_and_present();
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                win_x,
                win_y,
                win_w,
                win_h,
                SWP_SHOWWINDOW | SWP_NOACTIVATE,
            );
            Some(Self { state })
        }
    }

    /// 绑定主状态条句柄，用于回传实时拖拽选区和滚轮确认事件。
    pub fn set_owner(&mut self, owner: HWND) {
        self.state.owner_hwnd = owner;
    }

    /// 获取当前视口矩形（含编辑态拖拽中的实时草稿）。
    pub fn current_rect(&self) -> SelRect {
        self.state.vp
    }

    /// 更新边框位置与尺寸并立即重绘（常规或编辑态均适用）。
    pub fn set_rect(&mut self, vp: SelRect) {
        self.state.vp = vp;
        self.state.render_and_present();
    }

    /// 切换常规穿透模式与交互式选区编辑模式。
    pub fn set_edit_mode(&mut self, editing: bool, vp: SelRect) {
        self.state.editing = editing;
        self.state.vp = vp;
        self.state.hover = None;
        self.state.drag = None;
        unsafe {
            let ex = GetWindowLongPtrW(self.state.hwnd, GWL_EXSTYLE);
            let next_ex = if editing {
                ex & !(WS_EX_TRANSPARENT.0 as isize)
            } else {
                let _ = ReleaseCapture();
                ex | (WS_EX_TRANSPARENT.0 as isize)
            };
            SetWindowLongPtrW(self.state.hwnd, GWL_EXSTYLE, next_ex);
            let _ = SetWindowPos(
                self.state.hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
            let _ = SetWindowDisplayAffinity(self.state.hwnd, WDA_EXCLUDEFROMCAPTURE);
        }
        self.state.render_and_present();
    }
}

impl Drop for Border {
    fn drop(&mut self) {
        unsafe {
            if !self.state.hwnd.0.is_null() {
                SetWindowLongPtrW(self.state.hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(self.state.hwnd);
            }
            if !self.state.dib_bmp.0.is_null() {
                let _ = DeleteObject(self.state.dib_bmp.into());
            }
            if !self.state.mem_dc.0.is_null() {
                let _ = DeleteDC(self.state.mem_dc);
            }
        }
    }
}

/// 绘制边框像素：常规态仅画 2px 外框，编辑态叠加极低透明暖色底 + 8 个抓手 + 尺寸读数。
#[allow(clippy::too_many_arguments)]
fn render_border(
    pixmap: &mut Pixmap,
    vp_local: SelRect,
    vp_screen: SelRect,
    edge: i32,
    editing: bool,
    active_handle: Option<RegionHandle>,
    ui: Ui,
    p: &Palette,
) {
    let accent = p.accent;
    let x0 = vp_local.x as f32;
    let y0 = vp_local.y as f32;
    let w = vp_local.w as f32;
    let h = vp_local.h as f32;
    let e = edge as f32;

    if editing {
        // 内部铺 alpha=18/255 极浅暖色命中面：底层页面清晰可见且内部点击可平移
        if let Some(inner) = Rect::from_xywh(x0, y0, w, h) {
            let tint = [accent[0], accent[1], accent[2], 18];
            pixmap.fill_rect(inner, &paint_of(tint), Transform::identity(), None);
        }
        // 柔和 1px 内描边，增强浅/深底下的边界辨识度
        if let Some(inner_path) = rounded_path(
            SelRect {
                x: vp_local.x + 1,
                y: vp_local.y + 1,
                w: (vp_local.w - 2).max(1),
                h: (vp_local.h - 2).max(1),
            },
            1.0,
        ) {
            let stroke = Stroke {
                width: 1.0,
                ..Default::default()
            };
            let soft = [accent[0], accent[1], accent[2], 110];
            pixmap.stroke_path(&inner_path, &paint_of(soft), &stroke, Transform::identity(), None);
        }
    }

    // 四条 2px 暖陶土主边框（位于视口外侧紧贴边界，不遮挡内部像素）
    let border_paint = paint_of(accent);
    let strips = [
        Rect::from_xywh(x0 - e, y0 - e, w + e * 2.0, e),
        Rect::from_xywh(x0 - e, y0 + h, w + e * 2.0, e),
        Rect::from_xywh(x0 - e, y0, e, h),
        Rect::from_xywh(x0 + w, y0, e, h),
    ];
    for strip in strips.into_iter().flatten() {
        pixmap.fill_rect(strip, &border_paint, Transform::identity(), None);
    }

    if !editing {
        return;
    }

    // 8 个暖陶土抓手：4 个圆角方抓手 + 4 个边中点胶囊抓手
    let corner_s = ui.px(10.0).max(8);
    let pill_long = ui.px(18.0).max(14);
    let pill_short = ui.px(6.0).max(5);
    let mid_x = vp_local.x + vp_local.w / 2;
    let mid_y = vp_local.y + vp_local.h / 2;
    let rx1 = vp_local.x + vp_local.w;
    let ry1 = vp_local.y + vp_local.h;

    let handles = [
        (
            RegionHandle::TopLeft,
            SelRect {
                x: vp_local.x - corner_s / 2,
                y: vp_local.y - corner_s / 2,
                w: corner_s,
                h: corner_s,
            },
            ui.f(2.5),
        ),
        (
            RegionHandle::TopRight,
            SelRect {
                x: rx1 - corner_s / 2,
                y: vp_local.y - corner_s / 2,
                w: corner_s,
                h: corner_s,
            },
            ui.f(2.5),
        ),
        (
            RegionHandle::BottomLeft,
            SelRect {
                x: vp_local.x - corner_s / 2,
                y: ry1 - corner_s / 2,
                w: corner_s,
                h: corner_s,
            },
            ui.f(2.5),
        ),
        (
            RegionHandle::BottomRight,
            SelRect {
                x: rx1 - corner_s / 2,
                y: ry1 - corner_s / 2,
                w: corner_s,
                h: corner_s,
            },
            ui.f(2.5),
        ),
        (
            RegionHandle::Top,
            SelRect {
                x: mid_x - pill_long / 2,
                y: vp_local.y - pill_short / 2,
                w: pill_long,
                h: pill_short,
            },
            pill_short as f32 / 2.0,
        ),
        (
            RegionHandle::Bottom,
            SelRect {
                x: mid_x - pill_long / 2,
                y: ry1 - pill_short / 2,
                w: pill_long,
                h: pill_short,
            },
            pill_short as f32 / 2.0,
        ),
        (
            RegionHandle::Left,
            SelRect {
                x: vp_local.x - pill_short / 2,
                y: mid_y - pill_long / 2,
                w: pill_short,
                h: pill_long,
            },
            pill_short as f32 / 2.0,
        ),
        (
            RegionHandle::Right,
            SelRect {
                x: rx1 - pill_short / 2,
                y: mid_y - pill_long / 2,
                w: pill_short,
                h: pill_long,
            },
            pill_short as f32 / 2.0,
        ),
    ];

    let stroke = Stroke {
        width: ui.f(1.5).max(1.5),
        ..Default::default()
    };
    for (kind, rect, rad) in handles {
        let hot = active_handle == Some(kind);
        let fill = if hot { p.accent } else { p.bg };
        if let Some(path) = rounded_path(rect, rad) {
            pixmap.fill_path(
                &path,
                &paint_of(fill),
                tiny_skia::FillRule::Winding,
                Transform::identity(),
                None,
            );
            pixmap.stroke_path(&path, &paint_of(p.accent), &stroke, Transform::identity(), None);
        }
    }

    // 左上角轻量化实时尺寸读数胶囊（空间足够时显示）
    if vp_local.w >= ui.px(116.0) && vp_local.h >= ui.px(52.0) {
        let label = format!("{} × {}", vp_screen.w, vp_screen.h);
        let spec = dwrite::FontSpec::ui_medium(ui.f(11.5));
        let (tw, th) = dwrite::measure(&label, &spec);
        let pad_x = ui.px(7.0);
        let pad_y = ui.px(3.0);
        let bw = tw.ceil() as i32 + pad_x * 2;
        let bh = th.ceil() as i32 + pad_y * 2;
        let margin = ui.px(10.0);
        let badge = SelRect {
            x: vp_local.x + margin,
            y: vp_local.y + margin,
            w: bw,
            h: bh,
        };
        rounded_rect(pixmap, badge, ui.f(6.0), p.bg, Some(p.accent));
        dwrite::draw(
            pixmap,
            Point::new(
                badge.x as f32 + (badge.w as f32 - tw) / 2.0,
                badge.y as f32 + (badge.h as f32 - th) / 2.0,
            ),
            &label,
            &spec,
            p.text,
            Transform::identity(),
        );
    }
}

fn state_from(hwnd: HWND) -> Option<&'static mut BorderState> {
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
        if ptr == 0 {
            None
        } else {
            Some(&mut *(ptr as *mut BorderState))
        }
    }
}

fn client_pos(lparam: LPARAM) -> (i32, i32) {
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

fn virtual_screen() -> SelRect {
    unsafe {
        SelRect {
            x: GetSystemMetrics(SM_XVIRTUALSCREEN),
            y: GetSystemMetrics(SM_YVIRTUALSCREEN),
            w: GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
            h: GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
        }
    }
}

fn cursor_for_handle(handle: Option<RegionHandle>) -> windows::core::PCWSTR {
    match handle {
        Some(RegionHandle::Move) => IDC_SIZEALL,
        Some(RegionHandle::TopLeft | RegionHandle::BottomRight) => IDC_SIZENWSE,
        Some(RegionHandle::TopRight | RegionHandle::BottomLeft) => IDC_SIZENESW,
        Some(RegionHandle::Top | RegionHandle::Bottom) => IDC_SIZENS,
        Some(RegionHandle::Left | RegionHandle::Right) => IDC_SIZEWE,
        None => IDC_ARROW,
    }
}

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

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_SETCURSOR => {
            if let Some(st) = state_from(hwnd)
                && st.editing
            {
                let active = st.drag.as_ref().map(|d| d.handle).or(st.hover);
                let id = cursor_for_handle(active);
                unsafe {
                    if let Ok(cur) = LoadCursorW(None, id) {
                        SetCursor(Some(cur));
                    }
                }
                return LRESULT(1);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_LBUTTONDOWN => {
            if let Some(st) = state_from(hwnd)
                && st.editing
            {
                let (mx, my) = client_pos(lparam);
                if let Some(handle) = hit_test_handle(st.vp_local(), mx, my, st.ui) {
                    st.drag = Some(DragState {
                        handle,
                        start_screen: cursor_screen_pos(),
                        orig_vp: st.vp,
                    });
                    st.hover = Some(handle);
                    unsafe {
                        let _ = SetCapture(hwnd);
                    }
                    st.render_and_present();
                }
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let notify_owner_hwnd = {
                if let Some(st) = state_from(hwnd)
                    && st.editing
                {
                    if let Some(drag) = &st.drag {
                        let (sx, sy) = cursor_screen_pos();
                        let dx = sx - drag.start_screen.0;
                        let dy = sy - drag.start_screen.1;
                        let next = apply_handle_drag(drag.orig_vp, drag.handle, dx, dy, virtual_screen());
                        if next != st.vp {
                            st.vp = next;
                            st.render_and_present();
                            (!st.owner_hwnd.0.is_null()).then_some(st.owner_hwnd)
                        } else {
                            None
                        }
                    } else {
                        let (mx, my) = client_pos(lparam);
                        let next_hover = hit_test_handle(st.vp_local(), mx, my, st.ui);
                        if next_hover != st.hover {
                            st.hover = next_hover;
                            st.render_and_present();
                        }
                        track_leave(hwnd);
                        None
                    }
                } else {
                    None
                }
            };
            // 释放 `&mut BorderState` 后再同步通知主窗口，避免回调重入产生并发可变借用
            if let Some(owner) = notify_owner_hwnd {
                unsafe {
                    let _ = SendMessageW(owner, WM_APP_REGION_LIVE, Some(WPARAM(0)), Some(LPARAM(0)));
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if let Some(st) = state_from(hwnd)
                && st.drag.take().is_some()
            {
                unsafe {
                    let _ = ReleaseCapture();
                }
                st.render_and_present();
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            if let Some(st) = state_from(hwnd)
                && st.drag.take().is_some()
            {
                st.render_and_present();
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if let Some(st) = state_from(hwnd)
                && st.drag.is_none()
                && st.hover.take().is_some()
            {
                st.render_and_present();
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let commit_owner = {
                state_from(hwnd)
                    .filter(|st| st.editing && !st.owner_hwnd.0.is_null())
                    .map(|st| st.owner_hwnd)
            };
            // 释放 `&mut BorderState` 后再提交退出编辑态（回调内部会调用 `border.set_edit_mode`）
            if let Some(owner) = commit_owner {
                unsafe {
                    let _ = SendMessageW(owner, WM_APP_REGION_COMMIT, Some(WPARAM(0)), Some(LPARAM(0)));
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => LRESULT(0),
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Ui {
        Ui::from_dpi(96)
    }

    fn screen() -> SelRect {
        SelRect {
            x: -1920,
            y: 0,
            w: 3840,
            h: 1080,
        }
    }

    #[test]
    fn clamp_move_stays_inside_virtual_screen() {
        let vp = SelRect {
            x: 100,
            y: 100,
            w: 400,
            h: 300,
        };
        let moved_left = clamp_move(vp, -5000, -500, screen());
        assert_eq!(moved_left.x, -1920);
        assert_eq!(moved_left.y, 0);
        assert_eq!((moved_left.w, moved_left.h), (400, 300));

        let moved_right = clamp_move(vp, 5000, 5000, screen());
        assert_eq!(moved_right.x + moved_right.w, 1920);
        assert_eq!(moved_right.y + moved_right.h, 1080);
    }

    #[test]
    fn hit_test_covers_all_eight_handles_and_interior() {
        let vp = SelRect {
            x: 20,
            y: 20,
            w: 300,
            h: 200,
        };
        let ui = base();
        assert_eq!(hit_test_handle(vp, 20, 20, ui), Some(RegionHandle::TopLeft));
        assert_eq!(hit_test_handle(vp, 170, 20, ui), Some(RegionHandle::Top));
        assert_eq!(hit_test_handle(vp, 320, 20, ui), Some(RegionHandle::TopRight));
        assert_eq!(hit_test_handle(vp, 320, 120, ui), Some(RegionHandle::Right));
        assert_eq!(hit_test_handle(vp, 320, 220, ui), Some(RegionHandle::BottomRight));
        assert_eq!(hit_test_handle(vp, 170, 220, ui), Some(RegionHandle::Bottom));
        assert_eq!(hit_test_handle(vp, 20, 220, ui), Some(RegionHandle::BottomLeft));
        assert_eq!(hit_test_handle(vp, 20, 120, ui), Some(RegionHandle::Left));
        assert_eq!(hit_test_handle(vp, 170, 120, ui), Some(RegionHandle::Move));
        assert_eq!(hit_test_handle(vp, 0, 0, ui), None);
    }

    #[test]
    fn handle_drag_resizes_and_enforces_min_size_and_bounds() {
        let vp = SelRect {
            x: 200,
            y: 200,
            w: 300,
            h: 240,
        };
        let scr = SelRect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1080,
        };
        // 左上角往右下拖过头：宽高必须保底 MIN_REGION_SIZE，右下角不动
        let shrunk = apply_handle_drag(vp, RegionHandle::TopLeft, 500, 500, scr);
        assert_eq!((shrunk.w, shrunk.h), (MIN_REGION_SIZE, MIN_REGION_SIZE));
        assert_eq!(shrunk.x + shrunk.w, vp.x + vp.w);
        assert_eq!(shrunk.y + shrunk.h, vp.y + vp.h);

        // 右下角往屏幕外拉：钳位到屏幕边缘
        let expanded = apply_handle_drag(vp, RegionHandle::BottomRight, 5000, 5000, scr);
        assert_eq!(expanded.x, vp.x);
        assert_eq!(expanded.y, vp.y);
        assert_eq!(expanded.x + expanded.w, scr.w);
        assert_eq!(expanded.y + expanded.h, scr.h);
    }

    #[test]
    fn nudge_moves_by_delta_and_clamps() {
        let vp = SelRect {
            x: 5,
            y: 5,
            w: 200,
            h: 150,
        };
        let scr = SelRect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1080,
        };
        assert_eq!(
            nudge_rect(vp, -10, 1, scr),
            SelRect {
                x: 0,
                y: 6,
                w: 200,
                h: 150
            }
        );
    }

    #[test]
    fn render_border_edit_mode_fills_low_alpha_hit_surface() {
        let vp_local = SelRect {
            x: 8,
            y: 8,
            w: 200,
            h: 140,
        };
        let mut pm = Pixmap::new(216, 156).unwrap();
        render_border(
            &mut pm,
            vp_local,
            vp_local,
            2,
            true,
            Some(RegionHandle::TopRight),
            base(),
            &crate::theme::LIGHT,
        );
        // 内部中心像素 alpha 应 > 0（可命中拖拽平移）且足够通透（<= 32）
        let cx = 108u32;
        let cy = 78u32;
        let a = pm.pixel(cx, cy).unwrap().alpha();
        assert!(a > 0 && a <= 32, "编辑态内部应为极低透明命中层，实际 alpha={a}");

        // 常规态内部中心像素应完全透明（alpha == 0）
        let mut plain = Pixmap::new(216, 156).unwrap();
        render_border(
            &mut plain,
            vp_local,
            vp_local,
            2,
            false,
            None,
            base(),
            &crate::theme::LIGHT,
        );
        assert_eq!(plain.pixel(cx, cy).unwrap().alpha(), 0);
    }
}
