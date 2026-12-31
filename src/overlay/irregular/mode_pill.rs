// SPDX-License-Identifier: GPL-3.0-only
use super::*;

/// 顶部模式胶囊的点击命中项。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModePillHit {
    Mode(CaptureMode),
    ConfirmMultiWindow,
}

/// 顶部居中选区模式胶囊的纯几何布局。
#[derive(Clone, Debug, PartialEq)]
pub struct ModePillLayout {
    pub rect: SelRect,
    pub keycap: SelRect,
    pub segments: [(CaptureMode, SelRect); 4],
    pub divider_x: Option<i32>,
    pub confirm: Option<SelRect>,
    pub multi_count: usize,
}

impl ModePillLayout {
    /// 命中测试：返回命中的模式段或「完成 (N)」按钮。
    pub fn hit(&self, x: i32, y: i32) -> Option<ModePillHit> {
        if let Some(r) = self.confirm
            && in_rect(r, x, y)
        {
            return Some(ModePillHit::ConfirmMultiWindow);
        }
        for &(mode, r) in &self.segments {
            if in_rect(r, x, y) {
                return Some(ModePillHit::Mode(mode));
            }
        }
        None
    }

    /// 点是否落在胶囊外框内（命中胶囊任意位置均不透传到画布拖拽）。
    pub fn contains(&self, x: i32, y: i32) -> bool {
        in_rect(self.rect, x, y)
    }
}

/// 计算顶部居中选区模式胶囊布局（纯函数，支持多屏负坐标、HiDPI 与防截屏保护提示避让）。
pub fn layout_mode_pill(
    monitor: SelRect,
    protected_rect: Option<SelRect>,
    multi_count: usize,
    ui: Ui,
) -> ModePillLayout {
    let spec = FontSpec::ui_medium(ui.f(PILL_FONT_BASE));
    let pad_x = ui.px(PILL_PAD_X_BASE);
    let pad_y = ui.px(PILL_PAD_Y_BASE);
    let seg_gap = ui.px(PILL_SEG_GAP_BASE);
    let seg_pad_x = ui.px(PILL_SEG_PAD_X_BASE);
    let icon_sz = ui.px(PILL_ICON_SIZE_BASE);
    let icon_gap = ui.px(PILL_ICON_GAP_BASE);
    let keycap_sz = ui.px(PILL_KEYCAP_SIZE_BASE);
    let keycap_gap = ui.px(5.0);
    let pill_h = ui.px(PILL_H_BASE);
    let seg_h = (pill_h - pad_y * 2).max(1);

    let mut seg_widths = [0i32; 4];
    for (i, mode) in CaptureMode::ALL.iter().enumerate() {
        let (tw, _) = dwrite::measure(mode.label(), &spec);
        seg_widths[i] = seg_pad_x * 2 + icon_sz + icon_gap + tw.ceil() as i32;
    }

    let confirm_w = if multi_count > 0 {
        let label = format!("完成 ({multi_count})");
        let (tw, _) = dwrite::measure(&label, &spec);
        Some(seg_pad_x * 2 + icon_sz + icon_gap + tw.ceil() as i32)
    } else {
        None
    };

    let divider_gap = ui.px(6.0);
    let segments_total: i32 = seg_widths.iter().sum::<i32>() + seg_gap * 3;
    let confirm_extra = confirm_w.map(|w| divider_gap * 2 + 1 + w).unwrap_or(0);
    let total_w = pad_x * 2 + keycap_sz + keycap_gap + segments_total + confirm_extra;

    let side_margin = ui.px(PILL_SIDE_MARGIN_BASE);
    let min_x = monitor.x + side_margin;
    let max_x = (monitor.x + monitor.w - total_w - side_margin).max(min_x);
    let x = (monitor.x + (monitor.w - total_w) / 2).clamp(min_x, max_x);

    let default_y = monitor.y + ui.px(PILL_TOP_MARGIN_BASE);
    let nudged_y = match protected_rect {
        Some(pr) if intersect_rect(pr, monitor).is_some() => pr.y + pr.h + ui.px(PILL_PROTECTED_GAP_BASE),
        _ => default_y,
    };
    let min_y = monitor.y + side_margin;
    let max_y = (monitor.y + monitor.h - pill_h - side_margin).max(min_y);
    let y = nudged_y.clamp(min_y, max_y);

    let rect = SelRect {
        x,
        y,
        w: total_w,
        h: pill_h,
    };

    let mut cx = x + pad_x;
    let keycap = SelRect {
        x: cx,
        y: y + (pill_h - keycap_sz) / 2,
        w: keycap_sz,
        h: keycap_sz,
    };
    cx += keycap_sz + keycap_gap;

    let seg_y = y + pad_y;
    let mut segments = [(CaptureMode::Rect, SelRect { x: 0, y: 0, w: 0, h: 0 }); 4];
    for (i, &mode) in CaptureMode::ALL.iter().enumerate() {
        let w = seg_widths[i];
        segments[i] = (
            mode,
            SelRect {
                x: cx,
                y: seg_y,
                w,
                h: seg_h,
            },
        );
        cx += w + seg_gap;
    }

    let (divider_x, confirm) = if let Some(cw) = confirm_w {
        let dx = cx - seg_gap + divider_gap;
        let cr = SelRect {
            x: dx + 1 + divider_gap,
            y: seg_y,
            w: cw,
            h: seg_h,
        };
        (Some(dx), Some(cr))
    } else {
        (None, None)
    };

    ModePillLayout {
        rect,
        keycap,
        segments,
        divider_x,
        confirm,
        multi_count,
    }
}

/// 绘制顶部居中 Claude Editorial 选区模式胶囊（支持浅/深色主题、悬停高亮与「完成 (N)」按钮）。
pub fn draw_mode_pill(
    pixmap: &mut Pixmap,
    layout: &ModePillLayout,
    active: CaptureMode,
    hover: Option<ModePillHit>,
    p: &Palette,
    ui: Ui,
) {
    let radius = layout.rect.h as f32 * 0.5;
    let fill = [p.bg[0], p.bg[1], p.bg[2], 248];
    draw_floating_surface(
        pixmap,
        layout.rect,
        radius,
        fill,
        Some(p.border),
        ui.scale(),
        ShadowStyle::Compact,
    );

    let dark = p.bg[0] < 128;
    // 左侧紧凑 `Q` 雕塑玻璃键帽提示
    crate::render::glass::render_glass_lens(
        pixmap,
        layout.keycap,
        ui.f(5.5),
        dark,
        ui.scale(),
        crate::render::glass::LensStyle::Keycap {
            hovered: false,
            capturing: false,
        },
    );
    let key_spec = FontSpec::mono_medium(ui.f(PILL_KEYCAP_FONT_BASE));
    let (kw, kh) = dwrite::measure("Q", &key_spec);
    dwrite::draw(
        pixmap,
        Point::new(
            layout.keycap.x as f32 + (layout.keycap.w as f32 - kw) * 0.5,
            layout.keycap.y as f32 + (layout.keycap.h as f32 - kh) * 0.5 - ui.f(0.3),
        ),
        "Q",
        &key_spec,
        p.text_dim,
        Transform::identity(),
    );

    let spec = FontSpec::ui_medium(ui.f(PILL_FONT_BASE));
    let seg_pad_x = ui.f(PILL_SEG_PAD_X_BASE);
    let icon_sz = ui.f(PILL_ICON_SIZE_BASE);
    let icon_gap = ui.f(PILL_ICON_GAP_BASE);

    for &(mode, seg) in &layout.segments {
        let is_active = mode == active;
        let is_hover = hover == Some(ModePillHit::Mode(mode));
        let seg_r = seg.h as f32 * 0.5;
        let fg = if is_active {
            crate::render::glass::render_glass_lens(
                pixmap,
                seg,
                seg_r,
                dark,
                ui.scale(),
                crate::render::glass::LensStyle::Active,
            );
            p.accent_text
        } else if is_hover {
            crate::render::glass::render_glass_lens(
                pixmap,
                seg,
                seg_r,
                dark,
                ui.scale(),
                crate::render::glass::LensStyle::Hover,
            );
            p.text
        } else {
            p.text_dim
        };

        let icon_x = seg.x as f32 + seg_pad_x;
        let icon_y = seg.y as f32 + (seg.h as f32 - icon_sz) * 0.5;
        draw_mode_icon(pixmap, mode, icon_x, icon_y, icon_sz, fg, ui);

        let (_, th) = dwrite::measure(mode.label(), &spec);
        let tx = icon_x + icon_sz + icon_gap;
        let ty = seg.y as f32 + (seg.h as f32 - th) * 0.5 - ui.f(0.3);
        dwrite::draw(
            pixmap,
            Point::new(tx, ty),
            mode.label(),
            &spec,
            fg,
            Transform::identity(),
        );
    }

    if let (Some(dx), Some(cta)) = (layout.divider_x, layout.confirm) {
        let div_h = (cta.h - ui.px(8.0)).max(6);
        let div_y = cta.y + (cta.h - div_h) / 2;
        if let Some(dr) = Rect::from_xywh(dx as f32, div_y as f32, 1.0, div_h as f32) {
            pixmap.fill_rect(dr, &paint_of(p.divider), Transform::identity(), None);
        }

        let is_hover = hover == Some(ModePillHit::ConfirmMultiWindow);
        // 高反差无色单色主 CTA 胶囊（彻底清除旧暖陶土橙红悬停硬编码）
        crate::render::glass::render_glass_lens(
            pixmap,
            cta,
            cta.h as f32 * 0.5,
            dark,
            ui.scale(),
            crate::render::glass::LensStyle::TintedAccent,
        );
        if is_hover {
            crate::render::glass::render_glass_lens(
                pixmap,
                cta,
                cta.h as f32 * 0.5,
                dark,
                ui.scale(),
                crate::render::glass::LensStyle::Hover,
            );
        }

        let icon_x = cta.x as f32 + seg_pad_x;
        let icon_y = cta.y as f32 + (cta.h as f32 - icon_sz) * 0.5;
        draw_check_icon(pixmap, icon_x, icon_y, icon_sz, p.on_accent, ui);

        let label = format!("完成 ({})", layout.multi_count);
        let (_, th) = dwrite::measure(&label, &spec);
        let tx = icon_x + icon_sz + icon_gap;
        let ty = cta.y as f32 + (cta.h as f32 - th) * 0.5 - ui.f(0.3);
        dwrite::draw(
            pixmap,
            Point::new(tx, ty),
            &label,
            &spec,
            p.on_accent,
            Transform::identity(),
        );
    }
}

pub(super) fn draw_mode_icon(pixmap: &mut Pixmap, mode: CaptureMode, x: f32, y: f32, sz: f32, color: [u8; 4], ui: Ui) {
    let mut paint = paint_of(color);
    paint.anti_alias = true;
    let stroke = Stroke {
        width: ui.f(1.35),
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Default::default()
    };
    match mode {
        CaptureMode::Rect => {
            if let Some(r) = Rect::from_xywh(x + sz * 0.12, y + sz * 0.16, sz * 0.76, sz * 0.68) {
                let mut pb = PathBuilder::new();
                pb.push_rect(r);
                if let Some(path) = pb.finish() {
                    let dashed = Stroke {
                        dash: StrokeDash::new(vec![ui.f(2.6), ui.f(1.8)], 0.0),
                        ..stroke
                    };
                    pixmap.stroke_path(&path, &paint, &dashed, Transform::identity(), None);
                }
            }
        }
        CaptureMode::Freehand => {
            let mut pb = PathBuilder::new();
            pb.move_to(x + sz * 0.22, y + sz * 0.66);
            pb.cubic_to(
                x + sz * 0.06,
                y + sz * 0.24,
                x + sz * 0.56,
                y + sz * 0.06,
                x + sz * 0.84,
                y + sz * 0.34,
            );
            pb.cubic_to(
                x + sz * 0.98,
                y + sz * 0.56,
                x + sz * 0.72,
                y + sz * 0.84,
                x + sz * 0.42,
                y + sz * 0.78,
            );
            pb.cubic_to(
                x + sz * 0.28,
                y + sz * 0.75,
                x + sz * 0.20,
                y + sz * 0.84,
                x + sz * 0.16,
                y + sz * 0.92,
            );
            if let Some(path) = pb.finish() {
                pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
            }
        }
        CaptureMode::Polygon => {
            let verts = [
                (x + sz * 0.50, y + sz * 0.10),
                (x + sz * 0.90, y + sz * 0.40),
                (x + sz * 0.74, y + sz * 0.88),
                (x + sz * 0.24, y + sz * 0.88),
                (x + sz * 0.10, y + sz * 0.40),
            ];
            let mut pb = PathBuilder::new();
            pb.move_to(verts[0].0, verts[0].1);
            for &(vx, vy) in &verts[1..] {
                pb.line_to(vx, vy);
            }
            pb.close();
            if let Some(path) = pb.finish() {
                pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
            }
            for &(vx, vy) in &verts {
                let mut dot = PathBuilder::new();
                dot.push_circle(vx, vy, ui.f(1.3));
                if let Some(dp) = dot.finish() {
                    pixmap.fill_path(&dp, &paint, FillRule::Winding, Transform::identity(), None);
                }
            }
        }
        CaptureMode::MultiWindow => {
            // 后方错开的小窗口
            if let Some(back) = Rect::from_xywh(x + sz * 0.34, y + sz * 0.12, sz * 0.56, sz * 0.52) {
                let mut pb = PathBuilder::new();
                pb.push_rect(back);
                if let Some(path) = pb.finish() {
                    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
                }
            }
            // 前方窗口
            if let Some(front) = Rect::from_xywh(x + sz * 0.10, y + sz * 0.36, sz * 0.58, sz * 0.52) {
                let mut pb = PathBuilder::new();
                pb.push_rect(front);
                if let Some(path) = pb.finish() {
                    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
                }
            }
        }
    }
}

pub(super) fn draw_check_icon(pixmap: &mut Pixmap, x: f32, y: f32, sz: f32, color: [u8; 4], ui: Ui) {
    let mut pb = PathBuilder::new();
    pb.move_to(x + sz * 0.16, y + sz * 0.54);
    pb.line_to(x + sz * 0.42, y + sz * 0.78);
    pb.line_to(x + sz * 0.86, y + sz * 0.24);
    if let Some(path) = pb.finish() {
        let mut paint = paint_of(color);
        paint.anti_alias = true;
        let stroke = Stroke {
            width: ui.f(1.65),
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}
