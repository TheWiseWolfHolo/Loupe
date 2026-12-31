// SPDX-License-Identifier: GPL-3.0-only
//! 录后剪辑实时预览浮窗：紧贴剪辑控制条上方（空间不足时改下方）居中展示当前播放头帧，
//! 设置 `WDA_EXCLUDEFROMCAPTURE` 与 `WS_EX_NOACTIVATE`，随剪辑条拖拽联动，关闭时自动清理 GDI 资源。

use tiny_skia::{FilterQuality, Pixmap, PixmapPaint, PixmapRef, Transform};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION, DeleteDC, DeleteObject, HBITMAP, HDC};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowRect, HWND_TOPMOST, IDC_ARROW,
    LoadCursorW, RegisterClassW, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SetWindowDisplayAffinity,
    SetWindowPos, ULW_ALPHA, UpdateLayeredWindow, WDA_EXCLUDEFROMCAPTURE, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use super::trim::PlaybackSpeed;
use crate::editor::Point;
use crate::overlay::barkit;
use crate::overlay::geometry::SelRect;
use crate::overlay::shape::rounded_rect;
use crate::overlay::ui::Ui;
use crate::render::text as dwrite;
use crate::theme::Palette;

const PREVIEW_CLASS: PCWSTR = w!("loupe.record.preview");
const MAX_CONTENT_W_BASE: f32 = 360.0;
const MAX_CONTENT_H_BASE: f32 = 220.0;
const MIN_CONTENT_W_BASE: f32 = 120.0;
const MIN_CONTENT_H_BASE: f32 = 72.0;
const CARD_PAD_BASE: f32 = 6.0;
const CARD_RADIUS_BASE: f32 = 11.0;
const DOCK_GAP_BASE: f32 = 8.0;

/// 预览浮窗几何布局（纯计算，便于测试）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PreviewLayout {
    /// 浮窗屏幕矩形。
    pub window: SelRect,
    /// 画面内容区在浮窗内的客户区矩形。
    pub content: SelRect,
}

/// 根据录制画面尺寸、剪辑条位置与虚拟屏范围计算预览浮窗尺寸与停靠位置。
pub fn compute_layout(
    src_w: u32,
    src_h: u32,
    bar_rect: SelRect,
    screen: (i32, i32, i32, i32),
    ui: Ui,
) -> PreviewLayout {
    let (sx, sy, sw, sh) = screen;
    let pad = ui.px(CARD_PAD_BASE);
    let gap = ui.px(DOCK_GAP_BASE);
    let max_w = ui
        .px(MAX_CONTENT_W_BASE)
        .min((sw * 2 / 5).max(ui.px(MIN_CONTENT_W_BASE)));
    let max_h = ui
        .px(MAX_CONTENT_H_BASE)
        .min((sh * 2 / 5).max(ui.px(MIN_CONTENT_H_BASE)));

    let fw = src_w.max(1) as f32;
    let fh = src_h.max(1) as f32;
    let scale = (max_w as f32 / fw).min(max_h as f32 / fh).min(1.0);
    let mut cw = (fw * scale).round() as i32;
    let mut ch = (fh * scale).round() as i32;
    if cw < ui.px(MIN_CONTENT_W_BASE) && ch < ui.px(MIN_CONTENT_H_BASE) {
        let up = (ui.px(MIN_CONTENT_W_BASE) as f32 / fw).min(ui.px(MIN_CONTENT_H_BASE) as f32 / fh);
        cw = (fw * up).round().max(48.0) as i32;
        ch = (fh * up).round().max(36.0) as i32;
    }
    cw = cw.clamp(48, max_w);
    ch = ch.clamp(36, max_h);

    let win_w = cw + pad * 2;
    let win_h = ch + pad * 2;
    let margin = ui.px(8.0);
    let min_x = sx + margin;
    let max_x = (sx + sw - win_w - margin).max(min_x);
    let x = (bar_rect.x + (bar_rect.w - win_w) / 2).clamp(min_x, max_x);

    let above = bar_rect.y - win_h - gap;
    let below = bar_rect.y + bar_rect.h + gap;
    let y = if above >= sy + margin {
        above
    } else if below + win_h <= sy + sh - margin {
        below
    } else {
        (sy + margin).min((sy + sh - win_h - margin).max(sy))
    };

    PreviewLayout {
        window: SelRect {
            x,
            y,
            w: win_w,
            h: win_h,
        },
        content: SelRect {
            x: pad,
            y: pad,
            w: cw,
            h: ch,
        },
    }
}

/// 剪辑预览浮窗实例（RAII 管理窗口与 DIB 内存表面）。
pub struct PreviewWindow {
    hwnd: HWND,
    mem_dc: HDC,
    dib_bmp: HBITMAP,
    dib_bits: *mut u8,
    layout: PreviewLayout,
    ui: Ui,
    palette: &'static Palette,
}

impl PreviewWindow {
    /// 创建并显示剪辑预览浮窗。
    pub fn spawn(
        hinstance: HINSTANCE,
        src_w: u32,
        src_h: u32,
        bar_rect: SelRect,
        screen: (i32, i32, i32, i32),
        ui: Ui,
        palette: &'static Palette,
    ) -> Option<Self> {
        let layout = compute_layout(src_w, src_h, bar_rect, screen, ui);
        let r = layout.window;
        unsafe {
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(preview_wndproc),
                hInstance: hinstance,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: PREVIEW_CLASS,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);

            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                PREVIEW_CLASS,
                w!("Loupe 剪辑预览"),
                WS_POPUP,
                r.x,
                r.y,
                r.w,
                r.h,
                None,
                None,
                Some(hinstance),
                None,
            )
            .ok()?;
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);

            let Ok((mem_dc, dib_bmp, dib_bits)) = crate::overlay::surface::create_dib_surface(r.w as u32, r.h as u32)
            else {
                let _ = DestroyWindow(hwnd);
                return None;
            };
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                r.x,
                r.y,
                r.w,
                r.h,
                SWP_SHOWWINDOW | SWP_NOACTIVATE,
            );
            Some(Self {
                hwnd,
                mem_dc,
                dib_bmp,
                dib_bits,
                layout,
                ui,
                palette,
            })
        }
    }

    /// 跨混合 DPI 显示器切换缩放后重算预览窗几何与 DIB 表面。
    pub fn rescale(&mut self, src_w: u32, src_h: u32, bar_rect: SelRect, screen: (i32, i32, i32, i32), ui: Ui) {
        let next = compute_layout(src_w, src_h, bar_rect, screen, ui);
        let size_changed = next.window.w != self.layout.window.w || next.window.h != self.layout.window.h;
        if size_changed {
            let Ok((mem_dc, dib_bmp, dib_bits)) =
                crate::overlay::surface::create_dib_surface(next.window.w as u32, next.window.h as u32)
            else {
                return;
            };
            unsafe {
                if !self.dib_bmp.0.is_null() {
                    let _ = DeleteObject(self.dib_bmp.into());
                }
                if !self.mem_dc.0.is_null() {
                    let _ = DeleteDC(self.mem_dc);
                }
            }
            self.mem_dc = mem_dc;
            self.dib_bmp = dib_bmp;
            self.dib_bits = dib_bits;
        }
        self.ui = ui;
        self.layout = next;
        let r = self.layout.window;
        unsafe {
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), r.x, r.y, r.w, r.h, SWP_NOACTIVATE);
        }
    }

    /// 随剪辑条拖动重新停靠预览窗位置。
    pub fn dock_to_bar(&mut self, bar_rect: SelRect, screen: (i32, i32, i32, i32)) {
        let (sx, sy, sw, sh) = screen;
        let margin = self.ui.px(8.0);
        let gap = self.ui.px(DOCK_GAP_BASE);
        let win_w = self.layout.window.w;
        let win_h = self.layout.window.h;
        let min_x = sx + margin;
        let max_x = (sx + sw - win_w - margin).max(min_x);
        let nx = (bar_rect.x + (bar_rect.w - win_w) / 2).clamp(min_x, max_x);
        let above = bar_rect.y - win_h - gap;
        let below = bar_rect.y + bar_rect.h + gap;
        let ny = if above >= sy + margin {
            above
        } else if below + win_h <= sy + sh - margin {
            below
        } else {
            self.layout.window.y
        };
        self.layout.window.x = nx;
        self.layout.window.y = ny;
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                None,
                nx,
                ny,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    /// 将当前播放头帧双线性缩放绘入卡片并刷到分层窗口。
    pub fn render_frame(
        &self,
        rgba: &[u8],
        src_w: u32,
        src_h: u32,
        frame_idx: usize,
        total_frames: usize,
        speed: PlaybackSpeed,
    ) {
        let w = self.layout.window.w as u32;
        let h = self.layout.window.h as u32;
        let Some(mut pixmap) = Pixmap::new(w, h) else {
            return;
        };
        paint_preview_card(
            &mut pixmap,
            self.layout.content,
            rgba,
            src_w,
            src_h,
            frame_idx,
            total_frames,
            speed,
            self.ui,
            self.palette,
        );

        let mut bgra = Vec::with_capacity(pixmap.data().len());
        for px in pixmap.data().as_chunks::<4>().0 {
            bgra.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
        }
        unsafe {
            std::ptr::copy_nonoverlapping(bgra.as_ptr(), self.dib_bits, bgra.len());
            let mut rc = RECT::default();
            let _ = GetWindowRect(self.hwnd, &mut rc);
            let dst = POINT { x: rc.left, y: rc.top };
            let size = SIZE {
                cx: self.layout.window.w,
                cy: self.layout.window.h,
            };
            let src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                self.hwnd,
                None,
                Some(&dst),
                Some(&size),
                Some(self.mem_dc),
                Some(&src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
        }
    }
}

impl Drop for PreviewWindow {
    fn drop(&mut self) {
        unsafe {
            if !self.hwnd.0.is_null() {
                let _ = DestroyWindow(self.hwnd);
            }
            if !self.dib_bmp.0.is_null() {
                let _ = DeleteObject(self.dib_bmp.into());
            }
            if !self.mem_dc.0.is_null() {
                let _ = DeleteDC(self.mem_dc);
            }
        }
    }
}

/// 纯 CPU 渲染预览卡片像素（供浮窗与单元测试共用）。
#[allow(clippy::too_many_arguments)]
pub fn paint_preview_card(
    pixmap: &mut Pixmap,
    content: SelRect,
    rgba: &[u8],
    src_w: u32,
    src_h: u32,
    frame_idx: usize,
    total_frames: usize,
    speed: PlaybackSpeed,
    ui: Ui,
    p: &Palette,
) {
    let full = SelRect {
        x: 0,
        y: 0,
        w: pixmap.width() as i32,
        h: pixmap.height() as i32,
    };
    barkit::bar_surface(pixmap, full, CARD_RADIUS_BASE, ui, p);

    if let Some(src_ref) = PixmapRef::from_bytes(rgba, src_w, src_h) {
        let sx = content.w as f32 / src_w.max(1) as f32;
        let sy = content.h as f32 / src_h.max(1) as f32;
        let paint = PixmapPaint {
            quality: FilterQuality::Bilinear,
            ..Default::default()
        };
        let tr = Transform::from_translate(content.x as f32, content.y as f32).pre_scale(sx, sy);
        pixmap.draw_pixmap(0, 0, src_ref, &paint, tr, None);
    }

    // 画面细边框
    rounded_rect(pixmap, content, 2.0, [0, 0, 0, 0], Some(p.border));

    // 右下角轻半透明帧号与倍速角标
    let badge_text = format!("{}/{} · {}", frame_idx + 1, total_frames.max(1), speed.label());
    let spec = dwrite::FontSpec::mono_medium(ui.f(10.5));
    let (tw, th) = dwrite::measure(&badge_text, &spec);
    let bx_pad = ui.px(7.0);
    let by_pad = ui.px(3.0);
    let bw = (tw.ceil() as i32 + bx_pad * 2).min(content.w - 4);
    let bh = (th.ceil() as i32 + by_pad * 2).min(content.h - 4);
    if bw > 12 && bh > 10 {
        let badge = SelRect {
            x: content.x + content.w - bw - ui.px(6.0),
            y: content.y + content.h - bh - ui.px(6.0),
            w: bw,
            h: bh,
        };
        rounded_rect(pixmap, badge, ui.f(5.0), [24, 24, 22, 200], Some([110, 106, 98, 160]));
        let tx = badge.x as f32 + (badge.w as f32 - tw) / 2.0;
        let ty = badge.y as f32 + (badge.h as f32 - th) / 2.0;
        dwrite::draw(
            pixmap,
            Point::new(tx, ty),
            &badge_text,
            &spec,
            [250, 249, 245, 255],
            Transform::identity(),
        );
    }
}

unsafe extern "system" fn preview_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_docks_above_bar_or_flips_below_when_near_top() {
        let ui = Ui::from_dpi(96);
        let screen = (0, 0, 1920, 1080);

        let bar_mid = SelRect {
            x: 600,
            y: 600,
            w: 584,
            h: 94,
        };
        let above = compute_layout(800, 600, bar_mid, screen, ui);
        assert!(above.window.y + above.window.h <= bar_mid.y);

        let bar_top = SelRect {
            x: 600,
            y: 20,
            w: 584,
            h: 94,
        };
        let below = compute_layout(800, 600, bar_top, screen, ui);
        assert!(below.window.y >= bar_top.y + bar_top.h);
    }

    #[test]
    fn paints_preview_card_with_scaled_frame_and_badge() {
        let ui = Ui::from_dpi(96);
        let bar = SelRect {
            x: 300,
            y: 500,
            w: 584,
            h: 94,
        };
        let layout = compute_layout(160, 120, bar, (0, 0, 1920, 1080), ui);
        let mut rgba = Vec::with_capacity(160 * 120 * 4);
        for _ in 0..(160 * 120) {
            rgba.extend_from_slice(&[217, 119, 87, 255]);
        }
        let frame = rgba;
        let mut pm = Pixmap::new(layout.window.w as u32, layout.window.h as u32).unwrap();
        paint_preview_card(
            &mut pm,
            layout.content,
            &frame,
            160,
            120,
            2,
            10,
            PlaybackSpeed::OneAndHalf,
            ui,
            &crate::theme::DARK,
        );
        let cx = (layout.content.x + layout.content.w / 2) as usize;
        let cy = (layout.content.y + layout.content.h / 2) as usize;
        let off = (cy * layout.window.w as usize + cx) * 4;
        assert!(pm.data()[off] > 200 && pm.data()[off + 3] == 255);
    }
}
