// SPDX-License-Identifier: GPL-3.0-only
//! 取色面板绘制：复用 `theme::chrome` 浮层卡片、色相条（横向渐变）、饱和度 / 明度方块、
//! 带缓存棋盘格底图的透明度滑条、取样标记与快捷色块。纯 CPU 渲染。

use tiny_skia::{
    Color, GradientStop, LinearGradient, PathBuilder, Pixmap, PixmapPaint, Rect, SpreadMode, Stroke, Transform,
};

use crate::editor::Point;
use crate::editor::palette::{QUICK, hsv_to_rgb};
use crate::overlay::SelRect;
use crate::overlay::shape::rounded_rect;
use crate::overlay::ui::Ui;
use crate::render::text::{self as dwrite, FontSpec};
use crate::theme::Palette;

use super::{ALPHA_MIN, ColorPanel};

/// 色相条渐变的 7 个锚点（红→黄→绿→青→蓝→品→红）。
const HUE_STOPS: [(u8, u8, u8); 7] = [
    (255, 0, 0),
    (255, 255, 0),
    (0, 255, 0),
    (0, 255, 255),
    (0, 0, 255),
    (255, 0, 255),
    (255, 0, 0),
];

/// 按透明度滑条尺寸预先构建一次棋盘格像素图（打开面板时计算一次，逐帧零重建）。
pub(super) fn build_checker_pixmap(w: u32, h: u32, ui: Ui) -> Option<Pixmap> {
    let mut pm = Pixmap::new(w.max(1), h.max(1))?;
    let cell = ui.px(5.0).max(3) as u32;
    let light = [238u8, 236, 230, 255];
    let dark = [194u8, 190, 182, 255];
    let data = pm.data_mut();
    for y in 0..h {
        let cy = y / cell;
        for x in 0..w {
            let cx = x / cell;
            let c = if (cx + cy) & 1 == 0 { light } else { dark };
            let off = ((y * w + x) * 4) as usize;
            data[off..off + 4].copy_from_slice(&c);
        }
    }
    Some(pm)
}

/// 绘制整个取色面板。
pub(in crate::overlay) fn render(pixmap: &mut Pixmap, panel: &ColorPanel, p: &Palette) {
    let ui = panel.ui();
    crate::theme::chrome::draw_editorial_card(
        pixmap,
        panel.rect,
        ui.f(10.0),
        p,
        ui.scale(),
        crate::theme::chrome::ShadowStyle::Compact,
    );
    draw_hue_strip(pixmap, panel);
    draw_sv_square(pixmap, panel);
    draw_alpha_strip(pixmap, panel, p);
    draw_hue_marker(pixmap, panel);
    draw_sv_marker(pixmap, panel);
    draw_alpha_marker(pixmap, panel);
    draw_quick(pixmap, panel, p);
}

/// 透明度滑条：复用缓存棋盘格底图 + 当前色从 15% 到 100% 横向渐变 + 右侧等宽百分比读数。
fn draw_alpha_strip(pixmap: &mut Pixmap, panel: &ColorPanel, p: &Palette) {
    let r = panel.alpha_rect();
    if let Some(checker) = panel.checker_pixmap() {
        pixmap.draw_pixmap(
            r.x,
            r.y,
            checker.as_ref(),
            &PixmapPaint::default(),
            Transform::identity(),
            None,
        );
    }
    let (x0, y0) = (r.x as f32, r.y as f32);
    let (x1, y1) = ((r.x + r.w) as f32, (r.y + r.h) as f32);
    if let Some(rect) = Rect::from_ltrb(x0, y0, x1, y1) {
        let rgb = hsv_to_rgb(panel.hsv().0, panel.hsv().1, panel.hsv().2);
        let min_a = (ALPHA_MIN * 255.0).round() as u8;
        let stops = vec![
            GradientStop::new(0.0, Color::from_rgba8(rgb[0], rgb[1], rgb[2], min_a)),
            GradientStop::new(1.0, Color::from_rgba8(rgb[0], rgb[1], rgb[2], 255)),
        ];
        fill_gradient(pixmap, rect, x0, y0, x1, y0, stops);
        // 1px 细边框让浅色透明度条与暖纸底面分界清晰
        if let Some(border_path) = crate::overlay::shape::rounded_path(r, 1.0) {
            let stroke = Stroke {
                width: 1.0,
                ..Default::default()
            };
            pixmap.stroke_path(
                &border_path,
                &crate::overlay::shape::paint_of(p.swatch_border),
                &stroke,
                Transform::identity(),
                None,
            );
        }
    }

    let pct = (panel.alpha() * 100.0).round() as i32;
    let label = format!("{pct}%");
    let lr = panel.alpha_label_rect();
    let spec = FontSpec::mono(panel.ui().f(11.0));
    let (tw, th) = dwrite::measure(&label, &spec);
    let tx = (lr.x + lr.w) as f32 - tw;
    let ty = lr.y as f32 + (lr.h as f32 - th) * 0.5;
    dwrite::draw(
        pixmap,
        Point::new(tx.max(lr.x as f32), ty),
        &label,
        &spec,
        p.text_dim,
        Transform::identity(),
    );
}

/// 透明度滑条上的位置标记（与色相条同款竖条）。
fn draw_alpha_marker(pixmap: &mut Pixmap, panel: &ColorPanel) {
    let r = panel.alpha_rect();
    let t = ((panel.alpha() - ALPHA_MIN) / (1.0 - ALPHA_MIN)).clamp(0.0, 1.0);
    let x = r.x + (t * r.w as f32).round() as i32;
    let (w, inset) = (panel.ui().px(3.0), panel.ui().px(1.0));
    let bar = SelRect {
        x: (x - w / 2).clamp(r.x, r.x + r.w - w),
        y: r.y + inset,
        w,
        h: r.h - inset * 2,
    };
    rounded_rect(
        pixmap,
        bar,
        panel.ui().f(1.5),
        [255, 255, 255, 255],
        Some([0, 0, 0, 140]),
    );
}

/// 色相条：横向渐变。
fn draw_hue_strip(pixmap: &mut Pixmap, panel: &ColorPanel) {
    let r = panel.hue_rect();
    let stops = HUE_STOPS
        .iter()
        .enumerate()
        .map(|(i, &(rr, gg, bb))| GradientStop::new(i as f32 / 6.0, Color::from_rgba8(rr, gg, bb, 255)))
        .collect();
    let (x0, y0) = (r.x as f32, r.y as f32);
    let (x1, y1) = ((r.x + r.w) as f32, (r.y + r.h) as f32);
    let Some(shader) = LinearGradient::new(
        tiny_skia::Point::from_xy(x0, y0),
        tiny_skia::Point::from_xy(x1, y0),
        stops,
        SpreadMode::Pad,
        Transform::identity(),
    ) else {
        return;
    };
    let paint = tiny_skia::Paint {
        shader,
        ..Default::default()
    };
    if let Some(rect) = Rect::from_ltrb(x0, y0, x1, y1) {
        pixmap.fill_rect(rect, &paint, Transform::identity(), None);
    }
}

/// 饱和度 / 明度方块：纯色底 + 白色横向渐变（饱和）+ 黑色纵向渐变（明度）。
fn draw_sv_square(pixmap: &mut Pixmap, panel: &ColorPanel) {
    let r = panel.sv_rect();
    let (x0, y0) = (r.x as f32, r.y as f32);
    let (x1, y1) = ((r.x + r.w) as f32, (r.y + r.h) as f32);
    let Some(rect) = Rect::from_ltrb(x0, y0, x1, y1) else {
        return;
    };
    let hue_rgb = hsv_to_rgb(panel.hsv().0, 1.0, 1.0);
    let mut base = tiny_skia::Paint::default();
    base.set_color_rgba8(hue_rgb[0], hue_rgb[1], hue_rgb[2], 255);
    pixmap.fill_rect(rect, &base, Transform::identity(), None);

    // 左侧白（饱和度 0）→ 右侧透明（饱和度 1）
    let white = vec![
        GradientStop::new(0.0, Color::from_rgba8(255, 255, 255, 255)),
        GradientStop::new(1.0, Color::from_rgba8(255, 255, 255, 0)),
    ];
    fill_gradient(pixmap, rect, x0, y0, x1, y0, white);
    // 上透明（明度 1）→ 下黑（明度 0）
    let black = vec![
        GradientStop::new(0.0, Color::from_rgba8(0, 0, 0, 0)),
        GradientStop::new(1.0, Color::from_rgba8(0, 0, 0, 255)),
    ];
    fill_gradient(pixmap, rect, x0, y0, x0, y1, black);
}

/// 用线性渐变填充矩形。
fn fill_gradient(pixmap: &mut Pixmap, rect: Rect, x0: f32, y0: f32, x1: f32, y1: f32, stops: Vec<GradientStop>) {
    let Some(shader) = LinearGradient::new(
        tiny_skia::Point::from_xy(x0, y0),
        tiny_skia::Point::from_xy(x1, y1),
        stops,
        SpreadMode::Pad,
        Transform::identity(),
    ) else {
        return;
    };
    let paint = tiny_skia::Paint {
        shader,
        ..Default::default()
    };
    pixmap.fill_rect(rect, &paint, Transform::identity(), None);
}

/// 色相条上的位置标记（竖条）。
fn draw_hue_marker(pixmap: &mut Pixmap, panel: &ColorPanel) {
    let r = panel.hue_rect();
    let x = r.x + (panel.hsv().0 / 360.0 * r.w as f32).round() as i32;
    let (w, inset) = (panel.ui().px(3.0), panel.ui().px(1.0));
    let bar = SelRect {
        x: (x - w / 2).clamp(r.x, r.x + r.w - w),
        y: r.y + inset,
        w,
        h: r.h - inset * 2,
    };
    rounded_rect(
        pixmap,
        bar,
        panel.ui().f(1.5),
        [255, 255, 255, 255],
        Some([0, 0, 0, 140]),
    );
}

/// 明度方块上的取样标记（圆环，白环 + 暗色描边保证深浅底都可见）。
fn draw_sv_marker(pixmap: &mut Pixmap, panel: &ColorPanel) {
    let r = panel.sv_rect();
    let (s, v) = (panel.hsv().1, panel.hsv().2);
    let cx = r.x as f32 + s * r.w as f32;
    let cy = r.y as f32 + (1.0 - v) * r.h as f32;
    let rad = panel.ui().f(5.0);
    ring(pixmap, cx, cy, rad, [0, 0, 0, 160], panel.ui().f(3.0));
    ring(pixmap, cx, cy, rad, [255, 255, 255, 255], panel.ui().f(2.0));
}

/// 描边圆环。
fn ring(pixmap: &mut Pixmap, cx: f32, cy: f32, r: f32, color: [u8; 4], width: f32) {
    let mut pb = PathBuilder::new();
    pb.push_circle(cx, cy, r);
    let Some(path) = pb.finish() else {
        return;
    };
    let mut paint = tiny_skia::Paint::default();
    paint.set_color_rgba8(color[0], color[1], color[2], color[3]);
    let stroke = Stroke {
        width,
        ..Default::default()
    };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}

/// 快捷色块：命中悬停或与当前色相同时高亮。
fn draw_quick(pixmap: &mut Pixmap, panel: &ColorPanel, p: &Palette) {
    let current = panel.color();
    for (i, &c) in QUICK.iter().enumerate() {
        let r = panel.quick_rect(i);
        rounded_rect(pixmap, r, panel.ui().f(4.0), c, Some(p.swatch_border));
        let same = c[..3] == current[..3];
        if panel.hover() == Some(i) || same {
            crate::overlay::shape::rounded_rect_outline(pixmap, r, panel.ui().f(4.0), p.accent);
        }
    }
}

#[cfg(test)]
mod visual_tests {
    use super::*;
    use crate::theme::{DARK, LIGHT};

    #[test]
    #[ignore = "视觉 QA 输出取色面板透明度滑条 Light/Dark PNG 到临时目录"]
    fn colorpanel_alpha_visual_dump() {
        let dir = std::env::temp_dir().join("loupe-visual-qa");
        let _ = std::fs::create_dir_all(&dir);
        let ui = Ui::from_dpi(144);
        let anchor = SelRect {
            x: 160,
            y: 340,
            w: ui.px(22.0),
            h: ui.px(22.0),
        };
        let bar = SelRect {
            x: 40,
            y: 332,
            w: ui.px(320.0),
            h: ui.px(34.0),
        };
        let mut panel = ColorPanel::open(anchor, bar, [217, 119, 87, 168], 640, 480, ui);
        let q2 = panel.quick_rect(2);
        panel.hover_at(q2.x + 4, q2.y + 4);

        for (name, pal, bg_rgba) in [
            ("light", &LIGHT, [236u8, 233, 225, 255]),
            ("dark", &DARK, [24u8, 24, 22, 255]),
        ] {
            let w = (panel.rect.x + panel.rect.w + 36) as u32;
            let h = (panel.rect.y + panel.rect.h + 36) as u32;
            let mut pm = Pixmap::new(w, h).unwrap();
            pm.fill(Color::from_rgba8(bg_rgba[0], bg_rgba[1], bg_rgba[2], bg_rgba[3]));
            render(&mut pm, &panel, pal);
            // 裁取面板及其周边柔影区便于清晰检视
            let crop_x = (panel.rect.x - 18).max(0) as u32;
            let crop_y = (panel.rect.y - 18).max(0) as u32;
            let crop_w = (panel.rect.w + 36).min(w as i32 - crop_x as i32) as u32;
            let crop_h = (panel.rect.h + 36).min(h as i32 - crop_y as i32) as u32;
            let mut out = Pixmap::new(crop_w, crop_h).unwrap();
            out.draw_pixmap(
                -(crop_x as i32),
                -(crop_y as i32),
                pm.as_ref(),
                &PixmapPaint::default(),
                Transform::identity(),
                None,
            );
            let path = dir.join(format!("colorpanel_{name}.png"));
            std::fs::write(&path, out.encode_png().unwrap()).unwrap();
            eprintln!("已输出 {path:?}");
        }
    }
}
