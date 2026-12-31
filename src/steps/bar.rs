// SPDX-License-Identifier: GPL-3.0-only
//! 步骤记录状态条，只绘制当前状态并把用户操作交给主窗口。

use tiny_skia::{Pixmap, Transform};
use windows::Win32::Foundation::{COLORREF, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION, DeleteDC, DeleteObject, GetMonitorInfoW, HBITMAP, HDC,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

use crate::editor::Point;
use crate::overlay::barkit::{self, Kind};
use crate::overlay::geometry::{SelRect, in_rect};
use crate::overlay::shape::rounded_rect;
use crate::overlay::surface::{convert_rgba_to_bgra, create_dib_surface};
use crate::overlay::ui::Ui;
use crate::render::text::{self, FontSpec};
use crate::theme::Palette;

const CLASS: PCWSTR = w!("loupe.steps.bar");
const ROW_H: f32 = 42.0;
const BUTTON_H: f32 = 28.0;
const PAD: f32 = 9.0;
const GAP: f32 = 6.0;
const MARGIN: f32 = 16.0;

#[repr(usize)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BarAction {
    Add = 1,
    Stop = 2,
    Cancel = 3,
    OpenFolder = 4,
    CopyMarkdown = 5,
    ExportPdf = 6,
    PinLong = 7,
    Close = 8,
    Organize = 9,
}

impl BarAction {
    pub(crate) fn from_wparam(value: WPARAM) -> Option<Self> {
        Self::RECORDING
            .into_iter()
            .chain(Self::REVIEW)
            .find(|action| *action as usize == value.0)
    }

    const RECORDING: [Self; 3] = [Self::Add, Self::Stop, Self::Cancel];
    const REVIEW: [Self; 6] = [
        Self::OpenFolder,
        Self::CopyMarkdown,
        Self::ExportPdf,
        Self::PinLong,
        Self::Organize,
        Self::Close,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Add => "加一步",
            Self::Stop => "停止",
            Self::Cancel => "取消",
            Self::OpenFolder => "打开文件夹",
            Self::CopyMarkdown => "复制 Markdown",
            Self::ExportPdf => "导出 PDF",
            Self::PinLong => "贴长图",
            Self::Close => "关闭",
            Self::Organize => "整理",
        }
    }

    const fn width(self) -> f32 {
        match self {
            Self::Add | Self::PinLong => 62.0,
            Self::Stop | Self::Cancel | Self::Organize | Self::Close => 54.0,
            Self::OpenFolder => 88.0,
            Self::CopyMarkdown => 118.0,
            Self::ExportPdf => 76.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BarState {
    Recording { count: usize, dropped: usize },
    Finishing { count: usize },
    Review { count: usize },
}

impl BarState {
    fn status(self) -> String {
        match self {
            Self::Recording { count, dropped: 0 } | Self::Review { count } => format!("{count} 步"),
            Self::Recording { count, dropped } => format!("{count} 步 · 漏记 {dropped}"),
            Self::Finishing { count } => format!("整理中 · {count} 步"),
        }
    }

    fn actions(self) -> &'static [BarAction] {
        match self {
            Self::Recording { .. } => &BarAction::RECORDING,
            Self::Finishing { .. } => &[],
            Self::Review { .. } => &BarAction::REVIEW,
        }
    }

    fn close_action(self) -> Option<BarAction> {
        match self {
            Self::Recording { .. } => Some(BarAction::Cancel),
            Self::Finishing { .. } => None,
            Self::Review { .. } => Some(BarAction::Close),
        }
    }
}

struct Layout {
    window: SelRect,
    status: SelRect,
    buttons: Vec<(SelRect, BarAction)>,
}

impl Layout {
    fn new(state: BarState, ui: Ui, area: RECT) -> Self {
        let pad = ui.px(PAD);
        let gap = ui.px(GAP);
        let margin = ui.px(MARGIN);
        let row_h = ui.px(ROW_H);
        let button_h = ui.px(BUTTON_H);
        let max_w = (area.right - area.left - 2 * margin).max(2 * pad + 1);
        let status_w = ui
            .px(if matches!(state, BarState::Review { .. }) {
                64.0
            } else {
                136.0
            })
            .min(max_w - 2 * pad);
        let status = SelRect {
            x: pad,
            y: 0,
            w: status_w,
            h: row_h,
        };
        let mut right = status.x + status.w;
        let mut x = right + gap;
        let mut row = 0;
        let mut buttons = Vec::with_capacity(state.actions().len());
        for &action in state.actions() {
            let w = ui.px(action.width()).min(max_w - 2 * pad);
            if x + w + pad > max_w {
                row += 1;
                x = pad;
            }
            buttons.push((
                SelRect {
                    x,
                    y: row * row_h + (row_h - button_h) / 2,
                    w,
                    h: button_h,
                },
                action,
            ));
            right = right.max(x + w);
            x += w + gap;
        }
        let (w, h) = (right + pad, (row + 1) * row_h);
        let window = SelRect {
            x: area.right - margin - w,
            y: (area.bottom - margin - h).max(area.top),
            w,
            h,
        };
        Self {
            window,
            status,
            buttons,
        }
    }

    fn hit(&self, x: i32, y: i32) -> Option<BarAction> {
        self.buttons
            .iter()
            .find(|(rect, _)| in_rect(*rect, x, y))
            .map(|(_, action)| *action)
    }
}

struct Surface {
    dc: HDC,
    bitmap: HBITMAP,
    bits: *mut u8,
}

impl Surface {
    fn new(rect: SelRect) -> Result<Self, String> {
        let (dc, bitmap, bits) = create_dib_surface(rect.w as u32, rect.h as u32)?;
        Ok(Self { dc, bitmap, bits })
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteDC(self.dc);
            let _ = DeleteObject(self.bitmap.into());
        }
    }
}

struct Context {
    owner: HWND,
    ui: Ui,
    palette: &'static Palette,
    area: RECT,
    layout: Layout,
    surface: Surface,
    state: BarState,
    hover: Option<BarAction>,
    tracking: bool,
}

pub(crate) struct Bar {
    hwnd: HWND,
}

impl Bar {
    pub(crate) fn open(owner: HWND, hinstance: HINSTANCE, ui: Ui, palette: &'static Palette) -> Result<Self, String> {
        let area = work_area()?;
        let state = BarState::Recording { count: 0, dropped: 0 };
        let layout = Layout::new(state, ui, area);
        let rect = layout.window;
        let surface = Surface::new(rect)?;
        let hwnd = unsafe {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: hinstance,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            if RegisterClassW(&wc) == 0 && GetLastError() != windows::Win32::Foundation::ERROR_CLASS_ALREADY_EXISTS {
                return Err("无法注册步骤记录状态条".into());
            }
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_NOACTIVATE,
                CLASS,
                w!("Loupe 步骤记录"),
                WS_POPUP,
                rect.x,
                rect.y,
                rect.w,
                rect.h,
                Some(owner),
                None,
                Some(hinstance),
                None,
            )
        }
        .map_err(|e| format!("创建步骤记录状态条失败：{e}"))?;
        let bar = Self { hwnd };
        let context = Box::new(Context {
            owner,
            ui,
            palette,
            area,
            layout,
            surface,
            state,
            hover: None,
            tracking: false,
        });
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(context) as isize);
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        }
        let context = context_from(hwnd).expect("状态条上下文已设置");
        present(hwnd, context, &context.layout, &context.surface, state, None)?;
        update_title(hwnd, state);
        let _ = unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
        Ok(bar)
    }

    pub(crate) fn update(&mut self, state: BarState) -> Result<(), String> {
        let context = context_from(self.hwnd).ok_or("步骤记录状态条已关闭")?;
        if context.state == state {
            return Ok(());
        }
        let layout = Layout::new(state, context.ui, context.area);
        let old = context.layout.window;
        let resized = layout.window.w != old.w || layout.window.h != old.h;
        let surface = resized.then(|| Surface::new(layout.window)).transpose()?;
        let hover = context
            .hover
            .filter(|action| state.actions().contains(action) && !resized);
        present(
            self.hwnd,
            context,
            &layout,
            surface.as_ref().unwrap_or(&context.surface),
            state,
            hover,
        )?;
        if let Some(surface) = surface {
            context.surface = surface;
        }
        context.layout = layout;
        context.state = state;
        context.hover = hover;
        update_title(self.hwnd, state);
        Ok(())
    }

    pub(crate) fn is_window(&self, hwnd: HWND) -> bool {
        self.hwnd == hwnd
    }
}

impl Drop for Bar {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

fn work_area() -> Result<RECT, String> {
    let mut cursor = POINT::default();
    unsafe { GetCursorPos(&mut cursor) }.map_err(|e| format!("无法读取鼠标位置：{e}"))?;
    let monitor = unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        return Err("无法读取当前显示器的工作区".into());
    }
    Ok(info.rcWork)
}

fn update_title(hwnd: HWND, state: BarState) {
    let title = HSTRING::from(format!("Loupe 步骤记录 · {}", state.status()));
    let _ = unsafe { SetWindowTextW(hwnd, &title) };
}

fn present(
    hwnd: HWND,
    context: &Context,
    layout: &Layout,
    surface: &Surface,
    state: BarState,
    hover: Option<BarAction>,
) -> Result<(), String> {
    let rect = layout.window;
    let image = paint(layout, context.ui, context.palette, state, hover)?;
    convert_rgba_to_bgra(image.data(), surface.bits as usize, rect.w, 0, 0, rect.w, rect.h, 1);
    let destination = POINT { x: rect.x, y: rect.y };
    let size = SIZE { cx: rect.w, cy: rect.h };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    unsafe {
        UpdateLayeredWindow(
            hwnd,
            None,
            Some(&destination),
            Some(&size),
            Some(surface.dc),
            Some(&POINT::default()),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        )
    }
    .map_err(|e| format!("显示步骤记录状态条失败：{e}"))
}

/// 把状态条画到像素图（上屏与离屏核对共用）。
fn paint(
    layout: &Layout,
    ui: Ui,
    palette: &Palette,
    state: BarState,
    hover: Option<BarAction>,
) -> Result<Pixmap, String> {
    let rect = layout.window;
    let mut image = Pixmap::new(rect.w as u32, rect.h as u32).ok_or("无法分配步骤记录状态条画布")?;
    let background = SelRect {
        x: 0,
        y: 0,
        w: rect.w,
        h: rect.h,
    };
    rounded_rect(&mut image, background, ui.f(10.0), palette.bg, Some(palette.border));
    let mut status = layout.status;
    if matches!(state, BarState::Recording { .. }) {
        let dot_size = ui.px(7.0);
        let dot = SelRect {
            x: status.x,
            y: (status.h - dot_size) / 2,
            w: dot_size,
            h: dot_size,
        };
        rounded_rect(&mut image, dot, dot_size as f32 * 0.5, palette.accent, None);
        status.x += dot_size + ui.px(GAP);
        status.w -= dot_size + ui.px(GAP);
    }
    let status_text = state.status();
    let status_color = if matches!(state, BarState::Recording { dropped, .. } if dropped > 0) {
        palette.warning
    } else {
        palette.text
    };
    draw_text(&mut image, status, &status_text, ui, status_color, false);
    for &(button, action) in &layout.buttons {
        let kind = match action {
            BarAction::Stop | BarAction::OpenFolder => Kind::Primary,
            BarAction::Cancel => Kind::Danger,
            _ => Kind::Quiet,
        };
        barkit::button(
            &mut image,
            button,
            action.label(),
            kind,
            hover == Some(action),
            ui,
            palette,
        );
    }
    Ok(image)
}

fn draw_text(image: &mut Pixmap, rect: SelRect, label: &str, ui: Ui, color: [u8; 4], centered: bool) {
    let font = FontSpec::ui_medium(ui.f(13.0));
    let (width, height) = text::measure(label, &font);
    let x = rect.x as f32
        + if centered {
            ((rect.w as f32 - width) * 0.5).max(0.0)
        } else {
            0.0
        };
    let y = rect.y as f32 + (rect.h as f32 - height) * 0.5;
    text::draw(image, Point::new(x, y), label, &font, color, Transform::identity());
}

fn context_from(hwnd: HWND) -> Option<&'static mut Context> {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut Context;
    unsafe { ptr.as_mut() }
}

fn hover(context: &mut Context, hwnd: HWND, action: Option<BarAction>) {
    if action != context.hover {
        context.hover = action;
        let _ = present(hwnd, context, &context.layout, &context.surface, context.state, action);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_NCDESTROY => {
            let ptr = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) } as *mut Context;
            if !ptr.is_null() {
                drop(unsafe { Box::from_raw(ptr) });
            }
        }
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_MOUSEMOVE | WM_MOUSELEAVE | WM_LBUTTONUP | WM_CLOSE => {
            if let Some(ctx) = context_from(hwnd) {
                let x = (lparam.0 as u16 as i16) as i32;
                let y = ((lparam.0 >> 16) as u16 as i16) as i32;
                let action = match msg {
                    WM_MOUSEMOVE => {
                        if !ctx.tracking {
                            let mut request = TRACKMOUSEEVENT {
                                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                                dwFlags: TME_LEAVE,
                                hwndTrack: hwnd,
                                dwHoverTime: 0,
                            };
                            ctx.tracking = unsafe { TrackMouseEvent(&mut request) }.is_ok();
                        }
                        let action = ctx.layout.hit(x, y);
                        hover(ctx, hwnd, action);
                        None
                    }
                    WM_MOUSELEAVE => {
                        ctx.tracking = false;
                        hover(ctx, hwnd, None);
                        None
                    }
                    WM_LBUTTONUP => ctx.layout.hit(x, y),
                    WM_CLOSE => ctx.state.close_action(),
                    _ => unreachable!(),
                };
                if let Some(action) = action {
                    let _ = unsafe {
                        PostMessageW(
                            Some(ctx.owner),
                            crate::app::WM_STEPS_BAR_ACTION,
                            WPARAM(action as usize),
                            LPARAM(hwnd.0 as isize),
                        )
                    };
                }
                return LRESULT(0);
            }
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_actions_follow_recording_finishing_and_review() {
        let area = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        let ui = Ui::from_scale(1.0);
        let layout = Layout::new(BarState::Recording { count: 12, dropped: 0 }, ui, area);
        let misses = Layout::new(
            BarState::Recording {
                count: 1234,
                dropped: 7,
            },
            ui,
            area,
        );
        assert_eq!(layout.window, misses.window, "进度更新时控件位置不变");
        assert_eq!(layout.hit(30, 21), None);
        assert_eq!(layout.hit(182, 21), Some(BarAction::Add));
        assert_eq!(layout.hit(246, 21), Some(BarAction::Stop));
        assert_eq!(layout.hit(306, 21), Some(BarAction::Cancel));
        assert!(
            Layout::new(BarState::Finishing { count: 12 }, ui, area)
                .buttons
                .is_empty()
        );
        let review = Layout::new(BarState::Review { count: 12 }, ui, area);
        assert_eq!(review.hit(123, 21), Some(BarAction::OpenFolder));
        assert_eq!(review.hit(232, 21), Some(BarAction::CopyMarkdown));
        assert_eq!(review.hit(335, 21), Some(BarAction::ExportPdf));
        assert_eq!(review.hit(410, 21), Some(BarAction::PinLong));
        assert_eq!(review.hit(474, 21), Some(BarAction::Organize));
        assert_eq!(review.hit(534, 21), Some(BarAction::Close));
    }

    #[test]
    fn review_wraps_within_negative_origin_work_area_at_high_dpi() {
        let area = RECT {
            left: -800,
            top: -100,
            right: 0,
            bottom: 680,
        };
        let layout = Layout::new(BarState::Review { count: 5 }, Ui::from_scale(3.0), area);
        assert!(layout.window.x >= area.left && layout.window.x + layout.window.w <= area.right);
        assert!(layout.window.y >= area.top && layout.window.y + layout.window.h <= area.bottom);
        assert!(layout.window.h > 126);
        for (rect, action) in layout.buttons {
            assert_eq!(BarAction::from_wparam(WPARAM(action as usize)), Some(action));
            assert!(rect.x >= 0 && rect.x + rect.w <= layout.window.w);
            assert!(rect.y >= 0 && rect.y + rect.h <= layout.window.h);
        }
    }

    /// 人工核对用：`cargo test steps_bar_visual_dump -- --ignored --nocapture`。
    #[test]
    #[ignore]
    fn steps_bar_visual_dump() {
        let area = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        let dir = std::env::temp_dir().join("loupe-visual-qa");
        std::fs::create_dir_all(&dir).unwrap();
        for (theme, palette) in [("light", &crate::theme::LIGHT), ("dark", &crate::theme::DARK)] {
            for (name, state, hover) in [
                (
                    "recording",
                    BarState::Recording { count: 3, dropped: 0 },
                    Some(BarAction::Add),
                ),
                (
                    "dropped",
                    BarState::Recording { count: 12, dropped: 2 },
                    Some(BarAction::Cancel),
                ),
                ("finishing", BarState::Finishing { count: 12 }, None),
                ("review", BarState::Review { count: 12 }, Some(BarAction::CopyMarkdown)),
            ] {
                let ui = Ui::from_scale(1.0);
                let layout = Layout::new(state, ui, area);
                let image = paint(&layout, ui, palette, state, hover).unwrap();
                let path = dir.join(format!("steps-bar-{name}-{theme}.png"));
                std::fs::write(&path, image.encode_png().unwrap()).unwrap();
                eprintln!("已输出 {path:?}");
            }
        }
    }
}
