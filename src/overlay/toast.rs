// SPDX-License-Identifier: GPL-3.0-only
//! 非阻塞提示。
//! 与取消二次确认（`cancel_hint`）同族：屏幕显示层、不进导出烘焙、不抢焦点。
//! 位置优先贴**选区下方**居中，下方塞不下翻到上方，最后钳回屏幕内。

use tiny_skia::{PathBuilder, Pixmap, Transform};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use super::Overlay;
use super::geometry::{SelRect, expand_rect};
use super::shape::paint_of;
use super::ui::Ui;
use crate::editor::Point;
use crate::render::glass::{GlassStyle, render_glass_surface};
use crate::render::text::{self as dwrite, FontSpec};
use crate::theme::Palette;

/// 非阻塞轻提示定时器 ID（不阻断交互，不关闭覆盖层，到点自动隐藏）。
pub(super) const NOTICE_TIMER_ID: usize = 21;
/// 非阻塞轻提示停留时长（毫秒）。
const NOTICE_SHOW_MS: u32 = 1600;

const RADIUS_BASE: f32 = 10.0;
const PAD_X_BASE: f32 = 14.0;
const PAD_Y_BASE: f32 = 8.0;
const FONT_BASE: f32 = 13.5;
const DOT_SPACE_BASE: f32 = 14.0;
/// 与选区之间的间距（基准像素）。
const GAP_BASE: f32 = 8.0;
/// 离屏幕边缘的最小留白。
const MARGIN_BASE: f32 = 4.0;

/// 已弹出的提示：矩形 + 文案（到点由定时器收起）。
pub(super) struct Toast {
    pub(super) rect: SelRect,
    text: String,
}

impl Overlay {
    /// 弹出非阻塞轻提示（如导出成功 / 吸色 / 历史切换 / 美化开关）：不截断交互，到点自动隐藏。
    pub(super) fn show_notice_toast(&mut self, msg: &str) {
        let old = self.notice_toast.take().map(|t| expand_rect(t.rect, 2));
        let (vw, vh) = (self.display.width() as i32, self.display.height() as i32);
        let anchor = self.selection.unwrap_or(SelRect {
            x: 0,
            y: 0,
            w: vw,
            h: 0,
        });
        let rect = toast_rect(msg, anchor, vw, vh, self.ui);
        self.notice_toast = Some(Toast {
            rect,
            text: msg.to_string(),
        });
        unsafe {
            let _ = SetTimer(Some(self.hwnd), NOTICE_TIMER_ID, NOTICE_SHOW_MS, None);
        }
        let dirty = super::geometry::union_rect(old, Some(expand_rect(rect, 2))).unwrap_or(expand_rect(rect, 2));
        self.repaint(dirty);
    }

    /// 非阻塞轻提示到点自动收起。
    pub(super) fn on_notice_toast_timer(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), NOTICE_TIMER_ID);
        }
        if self.series.size_input.is_some() {
            return;
        }
        if let Some(t) = self.notice_toast.take() {
            self.repaint(expand_rect(t.rect, 2));
        }
    }
}

/// 提示矩形：选区下方居中 → 塞不下翻上方 → 钳回屏幕内（纯函数，便于单测）。
pub(super) fn toast_rect(text: &str, anchor: SelRect, vw: i32, vh: i32, ui: Ui) -> SelRect {
    let spec = FontSpec::ui(ui.f(FONT_BASE));
    let (tw, th) = dwrite::measure(text, &spec);
    let w = (tw + ui.f(PAD_X_BASE) * 2.0 + ui.f(DOT_SPACE_BASE)).ceil() as i32;
    let h = (th + ui.f(PAD_Y_BASE) * 2.0).ceil() as i32;
    let gap = ui.px(GAP_BASE);
    let margin = ui.px(MARGIN_BASE);
    let below = anchor.y + anchor.h + gap;
    let above = anchor.y - gap - h;
    let y = if below + h + margin <= vh {
        below
    } else if above >= margin {
        above
    } else {
        // 上下都塞不下（选区几乎占满屏幕）：贴屏幕底部，宁可压住一点点内容
        (vh - h - margin).max(margin)
    };
    let cx = anchor.x + (anchor.w - w) / 2;
    SelRect {
        x: cx.clamp(margin, (vw - w - margin).max(margin)),
        y: y.clamp(margin, (vh - h - margin).max(margin)),
        w,
        h,
    }
}

/// 绘制液态玻璃非阻塞提示（屏幕显示层，不进导出烘焙）：无色光学水晶胶囊 + 发光矿物翠玉圆点。
pub(super) fn draw(pixmap: &mut Pixmap, toast: &Toast, p: &Palette, ui: Ui) {
    let dark = p.bg[0] < 128;
    let rad = (toast.rect.h as f32 * 0.48).min(ui.f(RADIUS_BASE * 1.8));
    render_glass_surface(pixmap, toast.rect, rad, dark, ui.scale(), GlassStyle::FloatingBar);
    let dot_r = ui.f(3.0);
    let cx = toast.rect.x as f32 + ui.f(PAD_X_BASE) + dot_r;
    let cy = toast.rect.y as f32 + toast.rect.h as f32 / 2.0;
    // 柔光外晕
    let mut halo_pb = PathBuilder::new();
    halo_pb.push_circle(cx, cy, dot_r * 1.9);
    if let Some(path) = halo_pb.finish() {
        let halo = [p.success[0], p.success[1], p.success[2], 52];
        pixmap.fill_path(
            &path,
            &paint_of(halo),
            tiny_skia::FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
    let mut pb = PathBuilder::new();
    pb.push_circle(cx, cy, dot_r);
    if let Some(path) = pb.finish() {
        pixmap.fill_path(
            &path,
            &paint_of(p.success),
            tiny_skia::FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
    let spec = FontSpec::ui(ui.f(FONT_BASE));
    let (_, th) = dwrite::measure(&toast.text, &spec);
    let x = cx + dot_r + ui.f(8.0);
    let y = toast.rect.y as f32 + (toast.rect.h as f32 - th) / 2.0;
    dwrite::draw(
        pixmap,
        Point::new(x, y),
        &toast.text,
        &spec,
        p.text,
        Transform::identity(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sel(x: i32, y: i32, w: i32, h: i32) -> SelRect {
        SelRect { x, y, w, h }
    }

    /// 选区下方有空间：提示落在选区下方、水平居中。
    #[test]
    fn toast_sits_below_selection() {
        let ui = Ui::from_dpi(96);
        let (vw, vh) = (1920, 1080);
        let anchor = sel(400, 300, 600, 300);
        let r = toast_rect("已保存 a.png · 点击定位文件", anchor, vw, vh, ui);
        assert!(r.y >= anchor.y + anchor.h, "应在选区下方：{r:?}");
        let want_cx = anchor.x + anchor.w / 2;
        let got_cx = r.x + r.w / 2;
        assert!((got_cx - want_cx).abs() <= 2, "应水平居中：{r:?}");
        assert!(r.x >= 0 && r.x + r.w <= vw && r.y + r.h <= vh);
    }

    /// 选区贴屏幕底：下方塞不下 → 翻到选区上方。
    #[test]
    fn toast_flips_above_when_no_room_below() {
        let ui = Ui::from_dpi(96);
        let (vw, vh) = (1920, 1080);
        let anchor = sel(400, 900, 600, 170);
        let r = toast_rect("已保存 a.png · 点击定位文件", anchor, vw, vh, ui);
        assert!(r.y + r.h <= anchor.y, "应放在选区上方：{r:?} / {anchor:?}");
    }

    /// 选区几乎占满屏幕：上下都塞不下也要钳回屏幕内（不越界）。
    #[test]
    fn toast_clamps_into_screen() {
        let ui = Ui::from_dpi(96);
        let (vw, vh) = (1366, 768);
        for anchor in [
            sel(0, 0, 1366, 768),
            sel(0, 0, 40, 30),
            sel(1330, 740, 36, 28),
            sel(600, 300, 1, 1),
        ] {
            let r = toast_rect("已保存 a.png · 点击定位文件", anchor, vw, vh, ui);
            assert!(r.x >= 0 && r.x + r.w <= vw, "越出屏幕：{r:?}（选区 {anchor:?}）");
            assert!(r.y >= 0 && r.y + r.h <= vh, "越出屏幕：{r:?}（选区 {anchor:?}）");
        }
    }

    /// 高 DPI 下提示同步放大。
    #[test]
    fn toast_scales_with_dpi() {
        let anchor = sel(100, 100, 800, 600);
        let norm = toast_rect("已保存 a.png · 点击定位文件", anchor, 1920, 1080, Ui::from_dpi(96));
        let hidpi = toast_rect("已保存 a.png · 点击定位文件", anchor, 3840, 2160, Ui::from_dpi(192));
        assert!(hidpi.h > norm.h && hidpi.w > norm.w, "高 DPI 应放大");
    }
}
