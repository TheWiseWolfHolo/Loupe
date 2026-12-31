// SPDX-License-Identifier: GPL-3.0-only
//! 智能打码候选框与悬停提示。

use tiny_skia::{LineCap, LineJoin, Paint, Stroke, StrokeDash, Transform};

use crate::editor::Point;
use crate::render::text::{self as dwrite, FontSpec};

use super::super::Overlay;
use super::super::geometry::{SelRect, expand_rect, intersect_rect, union_rect};
use super::super::shape::{rounded_path, rounded_rect};

impl Overlay {
    /// 悬停在智能打码候选细框上时局部刷新标签气泡。
    pub(in crate::overlay) fn on_smart_mask_hover(&mut self, x: i32, y: i32) {
        if self.smart_mask.is_none() {
            return;
        }
        let blocked = self.drag.is_some()
            || self.draft.is_some()
            || self.obj_drag.is_some()
            || self.ctrl_drag.is_some()
            || self.blur_slider_drag.is_some()
            || self.bar.as_ref().is_some_and(|b| b.contains_chrome(x, y));
        let next = if blocked {
            None
        } else {
            self.hit_smart_mask_candidate(x, y)
        };
        let prev = self.smart_mask.as_ref().and_then(|s| s.hover_idx);
        if next == prev {
            return;
        }
        let pad_x = self.ui.px(10.0);
        let pad_top = self.ui.px(36.0);
        let pad_extra_w = self.ui.px(210.0);
        let pad_extra_h = self.ui.px(48.0);
        let dirty = {
            let mut d = None;
            if let Some(sess) = self.smart_mask.as_ref() {
                for idx in [prev, next].into_iter().flatten() {
                    if let Some(it) = sess.items.get(idx) {
                        d = union_rect(
                            d,
                            Some(SelRect {
                                x: it.rect.0.floor() as i32 - pad_x,
                                y: it.rect.1.floor() as i32 - pad_top,
                                w: (it.rect.2 - it.rect.0).ceil() as i32 + pad_extra_w,
                                h: (it.rect.3 - it.rect.1).ceil() as i32 + pad_extra_h,
                            }),
                        );
                    }
                }
            }
            d
        };
        if let Some(sess) = self.smart_mask.as_mut() {
            sess.hover_idx = next;
        }
        if let Some(r) = dirty {
            let r = self.doc_rect_to_canvas(r);
            self.repaint(r);
        }
    }

    /// 屏幕显示层绘制智能打码候选细框与悬停类别胶囊（绝不进导出烘焙）。
    pub(in crate::overlay) fn draw_smart_mask_guides(&mut self, region: SelRect) {
        if !self.blur_row_visible() {
            return;
        }
        let Some(sess) = self.smart_mask.as_ref() else {
            return;
        };
        draw_smart_mask_guides_on(&mut self.display, sess, (0, 0), region, self.palette, self.ui);
    }
}

/// 在指定像素表面上绘制智能打码候选细框与悬停标签（`offset` 为目标表面相对文档原点的平移）。
pub(in crate::overlay) fn draw_smart_mask_guides_on(
    dst: &mut tiny_skia::Pixmap,
    sess: &super::SmartMaskSession,
    offset: (i32, i32),
    region: SelRect,
    p: &crate::theme::Palette,
    ui: crate::overlay::ui::Ui,
) {
    let shifted_sel = SelRect {
        x: sess.sel.x - offset.0,
        y: sess.sel.y - offset.1,
        w: sess.sel.w,
        h: sess.sel.h,
    };
    if intersect_rect(expand_rect(shifted_sel, 32), region).is_none() {
        return;
    }
    let hover = sess.hover_idx;
    let mut hover_badge: Option<(SelRect, String)> = None;

    for (i, item) in sess.items.iter().enumerate() {
        let is_hover = hover == Some(i);
        let box_rect = SelRect {
            x: item.rect.0.floor() as i32 - offset.0,
            y: item.rect.1.floor() as i32 - offset.1,
            w: (item.rect.2 - item.rect.0).ceil().max(1.0) as i32,
            h: (item.rect.3 - item.rect.1).ceil().max(1.0) as i32,
        };
        if intersect_rect(expand_rect(box_rect, 28), region).is_none() {
            continue;
        }
        let Some(path) = rounded_path(box_rect, ui.f(4.0)) else {
            continue;
        };
        let mut paint = Paint {
            anti_alias: true,
            ..Default::default()
        };
        if item.enabled {
            let a = p.accent;
            paint.set_color_rgba8(a[0], a[1], a[2], if is_hover { 245 } else { 140 });
            let stroke = Stroke {
                width: ui.f(if is_hover { 1.6 } else { 1.1 }).max(1.0),
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Default::default()
            };
            dst.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
        } else {
            let c = if is_hover { p.accent } else { p.text_dim };
            paint.set_color_rgba8(c[0], c[1], c[2], if is_hover { 235 } else { 175 });
            let stroke = Stroke {
                width: ui.f(if is_hover { 1.5 } else { 1.1 }).max(1.0),
                dash: StrokeDash::new(vec![ui.f(4.0), ui.f(3.0)], 0.0),
                ..Default::default()
            };
            dst.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
        }
        if is_hover {
            let hint = if item.enabled { "点击取消" } else { "点击打码" };
            hover_badge = Some((box_rect, format!("{} · {hint}", item.kind.label())));
        }
    }

    if let Some((box_rect, text)) = hover_badge {
        let spec = FontSpec::ui_medium(ui.f(11.0));
        let (tw, th) = dwrite::measure(&text, &spec);
        let pad_x = ui.px(7.0);
        let bw = tw.ceil() as i32 + pad_x * 2;
        let bh = th.ceil() as i32 + ui.px(6.0);
        let (vw, vh) = (dst.width() as i32, dst.height() as i32);
        let bx = box_rect.x.clamp(2, (vw - bw - 2).max(2));
        let by = if box_rect.y - bh - 4 >= 2 {
            box_rect.y - bh - 4
        } else {
            (box_rect.y + box_rect.h + 4).clamp(2, (vh - bh - 2).max(2))
        };
        let pill = SelRect {
            x: bx,
            y: by,
            w: bw,
            h: bh,
        };
        rounded_rect(dst, pill, ui.f(6.0), [p.bg[0], p.bg[1], p.bg[2], 246], Some(p.border));
        dwrite::draw(
            dst,
            Point::new((bx + pad_x) as f32, by as f32 + (bh as f32 - th) * 0.5),
            &text,
            &spec,
            p.text,
            Transform::identity(),
        );
    }
}
