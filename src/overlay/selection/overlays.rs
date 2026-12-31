// SPDX-License-Identifier: GPL-3.0-only
//! 屏幕显示层的「悬浮元素」（提示气泡 /二次确认提示 /快速保存轻提示）：
//! 三者都不进导出烘焙、都画在标注与工具栏之上。从 `selection` 拆出（把那边撑过 300 行）。

use crate::overlay::font::CHROME_PAD;
use crate::overlay::geometry::{SelRect, expand_rect, intersect_rect, union_rect};

use super::super::{Overlay, cancel_hint, magnifier, toast, toolbar};

/// 不动点脏区扩展：只要脏区触及任意悬浮控件（工具栏 / 浮层 / 气泡 / 尺寸条 / 放大镜等），
/// 立刻扩到其完整外框（含外缘留白），杜绝局部恢复后重绘整条导致的半边撕裂与悬停残框。
fn expand_dirty_for_chrome(mut r: SelRect, chrome: &[SelRect]) -> SelRect {
    for _ in 0..4 {
        let mut changed = false;
        for &box_r in chrome {
            if intersect_rect(box_r, r).is_some()
                && let Some(u) = union_rect(Some(r), Some(box_r))
                && u != r
            {
                r = u;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    r
}

impl Overlay {
    /// 悬浮控件（工具栏 / 浮层 / 尺寸胶囊 / 提示气泡 / 放大镜等）与脏区相交时扩到完整外框，
    /// 保证 `restore_region` 先把整个控件背后的底图还原干净，彻底杜绝局部重绘叠边与悬停残影。
    pub(super) fn expand_for_hint(&self, r: SelRect) -> SelRect {
        let mut chrome = Vec::with_capacity(12);
        let small_pad = self.ui.px(4.0).max(3);
        let bar_pad = self.ui.px(4.0).max(CHROME_PAD);
        if let Some(bar) = &self.bar
            && self.ocr.is_none()
        {
            chrome.push(expand_rect(bar.rect, bar_pad));
        }
        if let Some(pop) = &self.popover {
            chrome.push(expand_rect(pop.rect(), self.popover_dirty_pad()));
        }
        if let Some(info) = self.info_pill_rect() {
            chrome.push(expand_rect(info, small_pad));
        }
        if let Some(bubble) = &self.tip.bubble {
            chrome.push(expand_rect(bubble.rect, small_pad));
        }
        if let Some(h) = &self.cancel_hint {
            chrome.push(expand_rect(h.rect, small_pad));
        }
        if let Some(t) = &self.notice_toast {
            chrome.push(expand_rect(t.rect, small_pad));
        }
        if self.protected_hint_visible()
            && let Some(pr) = self.active_protected_rect
        {
            chrome.push(expand_rect(pr, super::super::surface::PROTECTED_SHADOW_PAD));
        }
        if self.mode_pill_visible()
            && let Some(mp) = self.mode_pill.as_ref()
        {
            chrome.push(expand_rect(mp.rect, super::super::irregular::MODE_PILL_SHADOW_PAD));
        }
        if self.magnifier_active()
            && let Some(m) = self.magnifier.rect
        {
            chrome.push(expand_rect(m, self.ui.px(3.0).max(magnifier::DIRTY_PAD)));
        }
        if let Some(o) = self.ocr.as_ref()
            && let Some(br) = o.view.bar_rect
        {
            chrome.push(expand_rect(br, bar_pad));
        }
        if let Some(sel) = self.selection
            && let Some(es) = self.edit_scroll.as_ref()
        {
            for rail in super::super::edit_scroll::chrome_rects(sel, es, self.display.width() as i32, self.ui)
                .into_iter()
                .flatten()
            {
                chrome.push(rail);
            }
        }
        expand_dirty_for_chrome(r, &chrome)
    }

    /// 按脏区绘制全部悬浮元素（谁可见画谁；都不在脏区内时什么也不做）。
    pub(super) fn draw_floaters(&mut self, region: SelRect) {
        // 7a) 防截屏保护提示胶囊：当前显示器顶部居中，不进导出烘焙，OCR / 文本编辑期间自动让位
        if self.protected_hint_visible()
            && let Some(text) = self.active_protected_hint.as_deref()
            && let Some(pr) = self.active_protected_rect
            && intersect_rect(expand_rect(pr, super::super::surface::PROTECTED_SHADOW_PAD), region).is_some()
        {
            super::super::surface::draw_protected_hint(&mut self.display, pr, text, self.palette, self.ui);
        }
        // 7a+) 选区模式切换胶囊（矩形 / 套索 / 多边形 / 多窗口 / 完成 CTA），仅普通截图无选区阶段展示
        if self.mode_pill_visible()
            && let Some(mp) = self.mode_pill.as_ref()
            && intersect_rect(
                expand_rect(mp.rect, super::super::irregular::MODE_PILL_SHADOW_PAD),
                region,
            )
            .is_some()
        {
            super::super::irregular::draw_mode_pill(
                &mut self.display,
                mp,
                self.capture_mode,
                self.mode_pill_hover,
                self.palette,
                self.ui,
            );
        }
        let small_pad = self.ui.px(4.0).max(3);
        // 7) 悬浮提示气泡：屏幕显示层、画在最上层，不进导出烘焙
        if let Some(bubble) = &self.tip.bubble
            && intersect_rect(expand_rect(bubble.rect, small_pad), region).is_some()
        {
            toolbar::tip::draw(&mut self.display, bubble, self.palette, self.ui);
        }
        // 7b) 取消二次确认提示：同样只在屏幕显示层
        if let Some(hint) = &self.cancel_hint
            && intersect_rect(expand_rect(hint.rect, small_pad), region).is_some()
        {
            cancel_hint::draw(&mut self.display, hint, self.palette, self.ui);
        }
        // 7c) 非阻塞轻提示
        if let Some(t) = &self.notice_toast
            && intersect_rect(expand_rect(t.rect, small_pad), region).is_some()
        {
            toast::draw(&mut self.display, t, self.palette, self.ui);
        }
        // 7d) 选区确认后按住 Alt 的十字对齐参考线 + 像素放大镜与取色器
        if self.magnifier_active() {
            // 框选前的全屏十字辅助线（设置里开启）。只画落在脏区里的那一段：
            // 画到脏区外的像素不会上屏，却会留在缓冲里被后面的重绘带出来
            if self.selection.is_none()
                && crate::settings::tuning::get().shot.guides
                && let Some((cx, cy)) = self.magnifier.cursor
            {
                let (vw, vh) = (self.display.width() as i32, self.display.height() as i32);
                let a = crate::theme::ACCENT_RGBA;
                let paint = crate::overlay::shape::paint_of([a[0], a[1], a[2], 185]);
                let lines = [
                    SelRect {
                        x: 0,
                        y: cy,
                        w: vw,
                        h: 1,
                    },
                    SelRect {
                        x: cx,
                        y: 0,
                        w: 1,
                        h: vh,
                    },
                ];
                for line in lines {
                    if let Some(part) = intersect_rect(line, region)
                        && let Some(rect) =
                            tiny_skia::Rect::from_xywh(part.x as f32, part.y as f32, part.w as f32, part.h as f32)
                    {
                        self.display
                            .fill_rect(rect, &paint, tiny_skia::Transform::identity(), None);
                    }
                }
            }
            if self.magnifier.alt_peek
                && let Some((cx, cy)) = self.magnifier.cursor
                && let Some(sel) = self.selection
                && intersect_rect(sel, region).is_some()
            {
                draw_crosshair_guides(&mut self.display, sel, cx, cy, self.ui);
            }
            if let Some(mr) = self.magnifier.rect
                && intersect_rect(expand_rect(mr, self.ui.px(3.0).max(magnifier::DIRTY_PAD)), region).is_some()
            {
                magnifier::draw(
                    &mut self.display,
                    &self.original,
                    &self.magnifier,
                    (self.capture.origin_x, self.capture.origin_y),
                    self.palette,
                    self.ui,
                );
            }
        }
        // 7e) 原位 OCR 选字层与浮动操作条（盖在选区与工具栏之上）
        if self.ocr_active() {
            self.draw_ocr_overlay();
        }
    }
}

/// 按住 `Alt` 呼出放大镜时，在选区内绘制贯穿光标的十字对齐辅助线（仅屏幕显示）。
fn draw_crosshair_guides(pixmap: &mut tiny_skia::Pixmap, sel: SelRect, cx: i32, cy: i32, ui: crate::overlay::ui::Ui) {
    let mut pb = tiny_skia::PathBuilder::new();
    let fx = cx as f32 + 0.5;
    let fy = cy as f32 + 0.5;
    if cx >= sel.x && cx <= sel.x + sel.w {
        pb.move_to(fx, sel.y as f32);
        pb.line_to(fx, (sel.y + sel.h) as f32);
    }
    if cy >= sel.y && cy <= sel.y + sel.h {
        pb.move_to(sel.x as f32, fy);
        pb.line_to((sel.x + sel.w) as f32, fy);
    }
    let Some(path) = pb.finish() else { return };
    let mut paint = tiny_skia::Paint::default();
    let a = crate::theme::ACCENT_RGBA;
    paint.set_color_rgba8(a[0], a[1], a[2], 185);
    let stroke = tiny_skia::Stroke {
        width: ui.f(1.0),
        ..Default::default()
    };
    pixmap.stroke_path(&path, &paint, &stroke, tiny_skia::Transform::identity(), None);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expand_dirty_for_chrome_covers_full_toolbar_on_single_button_hover_without_pulling_distant_widgets() {
        let bar = SelRect {
            x: 300,
            y: 700,
            w: 520,
            h: 44,
        };
        let popover = SelRect {
            x: 320,
            y: 740,
            w: 180,
            h: 120,
        };
        let top_pill = SelRect {
            x: 700,
            y: 16,
            w: 280,
            h: 36,
        };
        let hover_btn = SelRect {
            x: 420,
            y: 706,
            w: 32,
            h: 32,
        };
        let expanded = expand_dirty_for_chrome(hover_btn, &[bar, popover, top_pill]);
        assert!(
            expanded.x <= bar.x
                && expanded.y <= bar.y
                && expanded.x + expanded.w >= bar.x + bar.w
                && expanded.y + expanded.h >= popover.y + popover.h,
            "单按钮悬停脏区必须级联扩到完整工具栏与相交浮层：{expanded:?}"
        );
        assert!(expanded.y > top_pill.y + top_pill.h, "不应把远距顶部胶囊拉进脏区");
    }
}
