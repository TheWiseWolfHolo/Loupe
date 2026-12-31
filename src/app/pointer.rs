// SPDX-License-Identifier: GPL-3.0-only
//! Agent 在屏幕上圈出一块区域给用户看：一圈描边加一条说明，到时自己消失。
//!
//! 窗口带 `WS_EX_TRANSPARENT`，鼠标照常落到下面的程序上；不抢焦点，也不进截图。
//! 分层窗口提交一次位图后由系统保存内容，所以提交完就释放内存 DC，只留一个一次性定时器。

use std::sync::atomic::{AtomicIsize, Ordering};

use tiny_skia::{Pixmap, Stroke, Transform};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION, DeleteDC, DeleteObject};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

use crate::overlay::geometry::SelRect;
use crate::overlay::shape::{paint_of, rounded_path};
use crate::overlay::toolbar::tip::{Bubble, bubble_rect, draw};
use crate::overlay::ui::Ui;
use crate::theme::Palette;

pub(crate) const DEFAULT_SECONDS: u32 = 6;
pub(crate) const MAX_SECONDS: u32 = 60;
pub(crate) const MAX_LABEL_CHARS: usize = 80;

const TIMER_ID: usize = 1;
/// 描边离目标边缘的距离、描边粗细、圆角、说明与描边的间距、说明四周留给阴影的边。
const OUTSET_BASE: f32 = 5.0;
const STROKE_BASE: f32 = 3.0;
const RADIUS_BASE: f32 = 8.0;
const GAP_BASE: f32 = 6.0;
const SHADOW_PAD_BASE: f32 = 6.0;

/// 当前显示的指示窗口（只在主线程读写，同一时间最多一个）。
static CURRENT: AtomicIsize = AtomicIsize::new(0);

#[derive(Debug, PartialEq)]
struct Layout {
    window: SelRect,
    frame: SelRect,
    label: Option<SelRect>,
}

fn right(r: SelRect) -> i32 {
    r.x + r.w
}

fn bottom(r: SelRect) -> i32 {
    r.y + r.h
}

fn intersect(a: SelRect, b: SelRect) -> Option<SelRect> {
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    let (w, h) = (right(a).min(right(b)) - x, bottom(a).min(bottom(b)) - y);
    (w > 0 && h > 0).then_some(SelRect { x, y, w, h })
}

fn union(a: SelRect, b: SelRect) -> SelRect {
    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
    SelRect {
        x,
        y,
        w: right(a).max(right(b)) - x,
        h: bottom(a).max(bottom(b)) - y,
    }
}

fn grow(r: SelRect, by: i32) -> SelRect {
    SelRect {
        x: r.x - by,
        y: r.y - by,
        w: r.w + by * 2,
        h: r.h + by * 2,
    }
}

/// 全部用屏幕物理像素。目标完全落在屏幕外时返回 `None`。
/// 说明优先放在描边上方，放不下换到下方，上下都没位置就压在描边内侧顶部。
fn layout(target: SelRect, label_size: Option<(i32, i32)>, screen: SelRect, ui: Ui) -> Option<Layout> {
    let target = intersect(target, screen)?;
    let frame = intersect(grow(target, ui.px(OUTSET_BASE) + ui.px(STROKE_BASE)), screen)?;
    let (gap, pad) = (ui.px(GAP_BASE), ui.px(SHADOW_PAD_BASE));
    let label = label_size.map(|(w, h)| {
        let x = frame
            .x
            .clamp(screen.x + pad, (right(screen) - w - pad).max(screen.x + pad));
        let above = frame.y - gap - h;
        let below = bottom(frame) + gap;
        let y = if above >= screen.y + pad {
            above
        } else if below + h + pad <= bottom(screen) {
            below
        } else {
            frame.y + gap + ui.px(STROKE_BASE)
        };
        SelRect { x, y, w, h }
    });
    let window = label.map_or(frame, |label| union(frame, grow(label, pad)));
    Some(Layout {
        window: intersect(window, screen)?,
        frame,
        label,
    })
}

fn render(layout: &Layout, text: Option<&str>, palette: &Palette, ui: Ui) -> Option<Pixmap> {
    let mut pixmap = Pixmap::new(layout.window.w as u32, layout.window.h as u32)?;
    let local = |r: SelRect| SelRect {
        x: r.x - layout.window.x,
        y: r.y - layout.window.y,
        ..r
    };
    let stroke = ui.f(STROKE_BASE);
    let halo = stroke + ui.f(2.0);
    // 先画一圈略宽的底色再画强调色，深浅背景上都看得清
    let ring = grow(local(layout.frame), -((halo / 2.0).ceil() as i32));
    if let Some(path) = rounded_path(ring, ui.f(RADIUS_BASE)) {
        for (color, width) in [(palette.bg, halo), (palette.accent, stroke)] {
            let stroke = Stroke {
                width,
                ..Default::default()
            };
            pixmap.stroke_path(
                &path,
                &paint_of([color[0], color[1], color[2], 255]),
                &stroke,
                Transform::identity(),
                None,
            );
        }
    }
    if let (Some(rect), Some(text)) = (layout.label, text) {
        draw(&mut pixmap, &Bubble::new(local(rect), text.to_owned()), palette, ui);
    }
    Some(pixmap)
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_TIMER => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                let _ = KillTimer(Some(hwnd), TIMER_ID);
                let _ = CURRENT.compare_exchange(hwnd.0 as isize, 0, Ordering::AcqRel, Ordering::Acquire);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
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

/// 收起正在显示的指示。
pub(super) fn dismiss() {
    let previous = CURRENT.swap(0, Ordering::AcqRel);
    if previous != 0 {
        unsafe {
            let _ = DestroyWindow(HWND(previous as *mut _));
        }
    }
}

/// 在 `target`（屏幕物理像素）四周画出指示并保持 `seconds` 秒，返回实际圈出的范围。
/// 必须在主线程调用；新的指示会替换上一个。
pub(super) fn show(
    hinstance: HINSTANCE,
    target: SelRect,
    label: Option<&str>,
    seconds: u32,
    palette: &Palette,
    ui: Ui,
) -> Result<SelRect, String> {
    let dummy = SelRect { x: 0, y: 0, w: 1, h: 1 };
    let label_size = label.map(|text| {
        let r = bubble_rect(dummy, dummy, text, i32::MAX / 2, i32::MAX / 2, ui);
        (r.w, r.h)
    });
    let layout = layout(target, label_size, virtual_screen(), ui).ok_or("rect 不在任何显示器范围内")?;
    let pixmap = render(&layout, label, palette, ui).ok_or("无法分配指示画面")?;
    dismiss();
    let hwnd = unsafe { present(hinstance, &layout, &pixmap) }?;
    unsafe {
        if SetTimer(Some(hwnd), TIMER_ID, seconds.clamp(1, MAX_SECONDS) * 1000, None) == 0 {
            let _ = DestroyWindow(hwnd);
            return Err("无法设置指示的消失时间".into());
        }
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    CURRENT.store(hwnd.0 as isize, Ordering::Release);
    Ok(layout.frame)
}

/// 建窗并提交一次画面。失败时窗口已销毁。
unsafe fn present(hinstance: HINSTANCE, layout: &Layout, pixmap: &Pixmap) -> Result<HWND, String> {
    unsafe {
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance,
            lpszClassName: w!("loupe.agent.pointer"),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
            w!("loupe.agent.pointer"),
            w!(""),
            WS_POPUP,
            layout.window.x,
            layout.window.y,
            layout.window.w,
            layout.window.h,
            None,
            None,
            Some(hinstance),
            None,
        )
        .map_err(|error| format!("创建指示窗口失败：{error}"))?;
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        let (mem_dc, bmp, bits) = match crate::overlay::surface::create_dib_surface(pixmap.width(), pixmap.height()) {
            Ok(surface) => surface,
            Err(error) => {
                let _ = DestroyWindow(hwnd);
                return Err(error);
            }
        };
        // tiny-skia 输出预乘 RGBA，分层窗口要预乘 BGRA
        let dst = std::slice::from_raw_parts_mut(bits, pixmap.data().len());
        for (out, px) in dst
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(pixmap.data().as_chunks::<4>().0)
        {
            *out = [px[2], px[1], px[0], px[3]];
        }
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let presented = UpdateLayeredWindow(
            hwnd,
            None,
            Some(&POINT {
                x: layout.window.x,
                y: layout.window.y,
            }),
            Some(&SIZE {
                cx: layout.window.w,
                cy: layout.window.h,
            }),
            Some(mem_dc),
            Some(&POINT { x: 0, y: 0 }),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem_dc);
        if let Err(error) = presented {
            let _ = DestroyWindow(hwnd);
            return Err(format!("提交指示画面失败：{error}"));
        }
        Ok(hwnd)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: SelRect = SelRect {
        x: -1920,
        y: 0,
        w: 3840,
        h: 1080,
    };

    fn rect(x: i32, y: i32, w: i32, h: i32) -> SelRect {
        SelRect { x, y, w, h }
    }

    #[test]
    fn label_goes_above_then_below_then_inside() {
        let ui = Ui::from_scale(1.0);
        let label = Some((120, 26));

        let above = layout(rect(400, 300, 200, 80), label, SCREEN, ui).unwrap();
        assert_eq!(above.frame, rect(392, 292, 216, 96));
        assert_eq!(above.label, Some(rect(392, 260, 120, 26)));
        assert_eq!(above.window, rect(386, 254, 222, 134), "窗口包住描边、说明和它的阴影");

        let below = layout(rect(400, 10, 200, 80), label, SCREEN, ui).unwrap();
        assert_eq!(below.label.unwrap().y, bottom(below.frame) + 6);

        let inside = layout(rect(-1920, 0, 3840, 1080), label, SCREEN, ui).unwrap();
        assert_eq!(inside.frame, SCREEN, "整屏目标的描边收在屏幕内");
        assert_eq!(inside.label, Some(rect(-1914, 9, 120, 26)));
        assert_eq!(inside.window, SCREEN);
    }

    #[test]
    fn off_screen_target_is_rejected_and_partial_target_is_clipped() {
        let ui = Ui::from_scale(1.0);
        assert_eq!(layout(rect(5000, 5000, 10, 10), None, SCREEN, ui), None);

        let clipped = layout(rect(1900, 1000, 400, 400), None, SCREEN, ui).unwrap();
        assert_eq!(clipped.frame, rect(1892, 992, 28, 88));
        assert_eq!(clipped.window, clipped.frame);
    }

    #[test]
    fn render_draws_an_opaque_ring_and_leaves_the_target_clear() {
        let ui = Ui::from_scale(1.0);
        let palette = crate::theme::palette(crate::theme::Theme::Light);
        let layout = layout(rect(100, 100, 200, 100), None, SCREEN, ui).unwrap();
        let pixmap = render(&layout, None, palette, ui).unwrap();
        let alpha = |x: i32, y: i32| pixmap.data()[((y * layout.window.w + x) * 4 + 3) as usize];
        assert_eq!(alpha(layout.window.w / 2, 3), 255, "上边描边不透明");
        assert_eq!(alpha(layout.window.w / 2, layout.window.h / 2), 0, "目标内部保持透明");
    }
}
