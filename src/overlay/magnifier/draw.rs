// SPDX-License-Identifier: GPL-3.0-only
//! 像素放大镜与取色器绘制（纯 CPU `tiny-skia` + `DirectWrite`）：
//! 13×13 放大像素格 + 暖陶土中心准星 + Claude Editorial 底部信息卡（色块 / 等宽色值 / 坐标）。

use tiny_skia::{Pixmap, Rect, Stroke, Transform};

use crate::editor::Point;
use crate::overlay::geometry::SelRect;
use crate::overlay::shape::{paint_of, rounded_path, rounded_rect};
use crate::overlay::ui::Ui;
use crate::render::glass::{GlassStyle, render_glass_surface_with_cutout};
use crate::render::text::{self as dwrite, FontSpec};
use crate::theme::Palette;

use super::{ColorFmt, Magnifier};

/// 采样半径：6 → 13×13 像素网格，中心格正对光标像素。
const HALF: i32 = 6;
const GRID: i32 = HALF * 2 + 1;
const CELL_BASE: f32 = 12.0;
const PAD_BASE: f32 = 7.0;
const FOOTER_H_BASE: f32 = 56.0;
const OFFSET_X_BASE: f32 = 18.0;
const OFFSET_Y_BASE: f32 = 22.0;
const MARGIN_BASE: f32 = 8.0;

/// 读取未暗化原图指定坐标的 RGB（越界自动钳制到画面内）。
pub(super) fn sample_rgb(src: &Pixmap, x: i32, y: i32) -> [u8; 3] {
    let w = src.width() as i32;
    let h = src.height() as i32;
    if w <= 0 || h <= 0 {
        return [0, 0, 0];
    }
    let sx = x.clamp(0, w - 1) as usize;
    let sy = y.clamp(0, h - 1) as usize;
    let off = (sy * w as usize + sx) * 4;
    let d = src.data();
    [d[off], d[off + 1], d[off + 2]]
}

/// 按当前格式格式化色值（支持 HEX / hex / RGB / HSL / HSV / CMYK）。
pub(super) fn format_color(rgb: [u8; 3], fmt: ColorFmt) -> String {
    let (r, g, b) = (rgb[0], rgb[1], rgb[2]);
    match fmt {
        ColorFmt::Hex => format!("#{:02X}{:02X}{:02X}", r, g, b),
        ColorFmt::HexLower => format!("#{:02x}{:02x}{:02x}", r, g, b),
        ColorFmt::Rgb => format!("rgb({}, {}, {})", r, g, b),
        ColorFmt::Hsl => {
            let (h, s, l) = rgb_to_hsl(r, g, b);
            format!("hsl({h}, {s}%, {l}%)")
        }
        ColorFmt::Hsv => {
            let (h, s, v) = rgb_to_hsv(r, g, b);
            format!("hsv({h}, {s}%, {v}%)")
        }
        ColorFmt::Cmyk => {
            let (c, m, y, k) = rgb_to_cmyk(r, g, b);
            format!("cmyk({c}%, {m}%, {y}%, {k}%)")
        }
        ColorFmt::Oklch => {
            let lch = crate::editor::oklab::lab_to_lch(crate::editor::oklab::srgb_to_oklab([r, g, b, 255]));
            format!("oklch({:.2} {:.3} {:.0})", lch.l, lch.c, lch.h)
        }
    }
}

fn rgb_to_hsl(r: u8, g: u8, b: u8) -> (u16, u8, u8) {
    let rf = r as f32 / 255.0;
    let gf = g as f32 / 255.0;
    let bf = b as f32 / 255.0;
    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let delta = max - min;
    let l = (max + min) * 0.5;
    let s = if delta < 1e-6 {
        0.0
    } else {
        delta / (1.0 - (2.0 * l - 1.0).abs()).max(1e-6)
    };
    let h = hue_deg(rf, gf, bf, max, delta);
    (
        h.round().rem_euclid(360.0) as u16,
        (s * 100.0).round().clamp(0.0, 100.0) as u8,
        (l * 100.0).round().clamp(0.0, 100.0) as u8,
    )
}

fn rgb_to_hsv(r: u8, g: u8, b: u8) -> (u16, u8, u8) {
    let rf = r as f32 / 255.0;
    let gf = g as f32 / 255.0;
    let bf = b as f32 / 255.0;
    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let delta = max - min;
    let s = if max < 1e-6 { 0.0 } else { delta / max };
    let h = hue_deg(rf, gf, bf, max, delta);
    (
        h.round().rem_euclid(360.0) as u16,
        (s * 100.0).round().clamp(0.0, 100.0) as u8,
        (max * 100.0).round().clamp(0.0, 100.0) as u8,
    )
}

fn rgb_to_cmyk(r: u8, g: u8, b: u8) -> (u8, u8, u8, u8) {
    let rf = r as f32 / 255.0;
    let gf = g as f32 / 255.0;
    let bf = b as f32 / 255.0;
    let k = 1.0 - rf.max(gf).max(bf);
    if (1.0 - k) < 1e-6 {
        return (0, 0, 0, 100);
    }
    let denom = 1.0 - k;
    let c = ((1.0 - rf - k) / denom * 100.0).round().clamp(0.0, 100.0) as u8;
    let m = ((1.0 - gf - k) / denom * 100.0).round().clamp(0.0, 100.0) as u8;
    let y = ((1.0 - bf - k) / denom * 100.0).round().clamp(0.0, 100.0) as u8;
    let kp = (k * 100.0).round().clamp(0.0, 100.0) as u8;
    (c, m, y, kp)
}

fn hue_deg(rf: f32, gf: f32, bf: f32, max: f32, delta: f32) -> f32 {
    if delta < 1e-6 {
        return 0.0;
    }
    let raw = if (max - rf).abs() < 1e-6 {
        ((gf - bf) / delta) % 6.0
    } else if (max - gf).abs() < 1e-6 {
        (bf - rf) / delta + 2.0
    } else {
        (rf - gf) / delta + 4.0
    };
    let h = raw * 60.0;
    if h < 0.0 { h + 360.0 } else { h }
}

/// 计算放大镜卡片外框：默认位于光标右下方，贴近右/下屏幕边缘时自动翻转，始终落在屏内。
pub(super) fn card_rect(cx: i32, cy: i32, vw: i32, vh: i32, ui: Ui) -> SelRect {
    let cell = ui.px(CELL_BASE).max(6);
    let pad = ui.px(PAD_BASE);
    let grid_px = cell * GRID;
    let w = (grid_px + pad * 2).max(ui.px(170.0));
    let h = pad + grid_px + ui.px(FOOTER_H_BASE) + pad;
    let ox = ui.px(OFFSET_X_BASE);
    let oy = ui.px(OFFSET_Y_BASE);
    let margin = ui.px(MARGIN_BASE);

    let x = if cx + ox + w + margin <= vw {
        cx + ox
    } else {
        cx - ox - w
    };
    let y = if cy + oy + h + margin <= vh {
        cy + oy
    } else {
        cy - oy - h
    };
    SelRect {
        x: x.clamp(margin, (vw - w - margin).max(margin)),
        y: y.clamp(margin, (vh - h - margin).max(margin)),
        w,
        h,
    }
}

/// 将放大镜卡片绘制到 `display` 像素图（不进导出烘焙）。
pub(in crate::overlay) fn draw(
    pixmap: &mut Pixmap,
    original: &Pixmap,
    mag: &Magnifier,
    origin: (i32, i32),
    p: &Palette,
    ui: Ui,
) {
    let (Some((cx, cy)), Some(card)) = (mag.cursor, mag.rect) else {
        return;
    };
    let dark = p.bg[0] < 128;
    let cell = ui.px(CELL_BASE).max(6);
    let pad = ui.px(PAD_BASE);
    let grid_px = cell * GRID;
    let gx0 = card.x + (card.w - grid_px) / 2;
    let gy0 = card.y + pad;
    let grid_cutout = SelRect {
        x: gx0 + 1,
        y: gy0 + 1,
        w: (grid_px - 2).max(0),
        h: (grid_px - 2).max(0),
    };
    render_glass_surface_with_cutout(
        pixmap,
        card,
        ui.f(14.0),
        dark,
        ui.scale(),
        GlassStyle::FloatingBar,
        Some(grid_cutout),
    );

    // 1) 13×13 放大像素格（从原图未暗化像素读取）
    let mut paint = tiny_skia::Paint {
        anti_alias: false,
        ..Default::default()
    };
    for dy in -HALF..=HALF {
        for dx in -HALF..=HALF {
            let rgb = sample_rgb(original, cx + dx, cy + dy);
            paint.set_color_rgba8(rgb[0], rgb[1], rgb[2], 255);
            let px = (gx0 + (dx + HALF) * cell) as f32;
            let py = (gy0 + (dy + HALF) * cell) as f32;
            if let Some(r) = Rect::from_xywh(px, py, cell as f32, cell as f32) {
                pixmap.fill_rect(r, &paint, Transform::identity(), None);
            }
        }
    }

    // 2) 中性暖灰像素网格线（深浅底均清晰可见）+ PixPin 风格中心行/列半透明高亮带
    let grid_paint = paint_of([140, 138, 132, 46]);
    for i in 1..GRID {
        let lx = (gx0 + i * cell) as f32;
        if let Some(r) = Rect::from_xywh(lx, gy0 as f32, 1.0, grid_px as f32) {
            pixmap.fill_rect(r, &grid_paint, Transform::identity(), None);
        }
        let ly = (gy0 + i * cell) as f32;
        if let Some(r) = Rect::from_xywh(gx0 as f32, ly, grid_px as f32, 1.0) {
            pixmap.fill_rect(r, &grid_paint, Transform::identity(), None);
        }
    }
    let center_x = gx0 + HALF * cell;
    let center_y = gy0 + HALF * cell;
    let arm = (HALF * cell) as f32;
    let cell_f = cell as f32;
    // 中心行与中心列纯中性光学水晶指示带（零偏色、不污染像素色感；严格止于中心格四边）
    let band_paint = paint_of(if dark { [255, 255, 255, 62] } else { [20, 20, 24, 42] });
    for (bx, by, bw, bh) in [
        (gx0 as f32, center_y as f32, arm, cell_f),
        ((center_x + cell) as f32, center_y as f32, arm, cell_f),
        (center_x as f32, gy0 as f32, cell_f, arm),
        (center_x as f32, (center_y + cell) as f32, cell_f, arm),
    ] {
        if let Some(r) = Rect::from_xywh(bx, by, bw, bh) {
            pixmap.fill_rect(r, &band_paint, Transform::identity(), None);
        }
    }
    // 指示带外缘 1px 纯中性精密准星边线
    let rail_paint = paint_of(if dark { [255, 255, 255, 136] } else { [20, 20, 24, 118] });
    for (rx, ry, rw, rh) in [
        (gx0 as f32, center_y as f32, arm, 1.0),
        (gx0 as f32, (center_y + cell - 1) as f32, arm, 1.0),
        ((center_x + cell) as f32, center_y as f32, arm, 1.0),
        ((center_x + cell) as f32, (center_y + cell - 1) as f32, arm, 1.0),
        (center_x as f32, gy0 as f32, 1.0, arm),
        ((center_x + cell - 1) as f32, gy0 as f32, 1.0, arm),
        (center_x as f32, (center_y + cell) as f32, 1.0, arm),
        ((center_x + cell - 1) as f32, (center_y + cell) as f32, 1.0, arm),
    ] {
        if let Some(r) = Rect::from_xywh(rx, ry, rw, rh) {
            pixmap.fill_rect(r, &rail_paint, Transform::identity(), None);
        }
    }
    // 像素视窗 1px 直角细边框
    let grid_rect = SelRect {
        x: gx0,
        y: gy0,
        w: grid_px,
        h: grid_px,
    };
    if let Some(path) = rounded_path(grid_rect, 0.0) {
        let stroke = Stroke {
            width: 1.0,
            ..Default::default()
        };
        pixmap.stroke_path(&path, &paint_of(p.border), &stroke, Transform::identity(), None);
    }
    // 中心像素黑白双衬高对比光学靶框（全色域零偏色，任何色块下都如刀锋般清晰）
    let outer_box = SelRect {
        x: center_x - 1,
        y: center_y - 1,
        w: cell + 2,
        h: cell + 2,
    };
    if let Some(path) = rounded_path(outer_box, 1.0) {
        let outer = Stroke {
            width: ui.f(1.5).max(1.5),
            ..Default::default()
        };
        pixmap.stroke_path(&path, &paint_of([14, 14, 16, 238]), &outer, Transform::identity(), None);
    }
    let center_box = SelRect {
        x: center_x,
        y: center_y,
        w: cell,
        h: cell,
    };
    if let Some(path) = rounded_path(center_box, 0.0) {
        let inner = Stroke {
            width: 1.0,
            ..Default::default()
        };
        pixmap.stroke_path(
            &path,
            &paint_of([255, 255, 255, 245]),
            &inner,
            Transform::identity(),
            None,
        );
    }

    // 3) 底部读数区（三行清晰层次）：坐标 + Alt+C 提示 / 色块 + 色值 / 快捷键提示
    let fy = gy0 + grid_px + ui.px(6.0);
    let inner_x = gx0;
    let right_x = gx0 + grid_px;

    // 行 1：坐标（支持 P 键切换相对选区坐标与全局屏幕坐标）+ 右对齐 Alt+C 提示
    let coords = match mag.rel_origin {
        Some((rx, ry)) => format!("Δ({}, {})", cx - rx, cy - ry),
        None => format!("({}, {})", cx + origin.0, cy + origin.1),
    };
    let coord_spec = FontSpec::mono(ui.f(11.0));
    let (cw, _) = dwrite::measure(&coords, &coord_spec);
    dwrite::draw(
        pixmap,
        Point::new(inner_x as f32, fy as f32),
        &coords,
        &coord_spec,
        p.text_dim,
        Transform::identity(),
    );
    let alt_spec = FontSpec::ui(ui.f(9.5));
    for alt_hint in ["Alt+C 坐标", "Alt+C"] {
        let (aw, _) = dwrite::measure(alt_hint, &alt_spec);
        let ax = right_x as f32 - aw;
        if ax > inner_x as f32 + cw + ui.f(4.0) {
            dwrite::draw(
                pixmap,
                Point::new(ax, (fy + ui.px(1.0)) as f32),
                alt_hint,
                &alt_spec,
                p.text_dim,
                Transform::identity(),
            );
            break;
        }
    }

    // 行 2：采样色块 + 等宽色值（或已复制反馈）
    let row2_y = fy + ui.px(18.0);
    let center_rgb = sample_rgb(original, cx, cy);
    let sw = ui.px(12.0);
    let swatch = SelRect {
        x: inner_x,
        y: row2_y + ui.px(2.0),
        w: sw,
        h: sw,
    };
    rounded_rect(
        pixmap,
        swatch,
        ui.f(3.0),
        [center_rgb[0], center_rgb[1], center_rgb[2], 255],
        Some(p.swatch_border),
    );

    let (label, label_color, label_spec) = match &mag.copied {
        Some((msg, _)) => (msg.clone(), p.success, FontSpec::ui_medium(ui.f(11.0))),
        None => (
            format_color(center_rgb, mag.fmt),
            p.text,
            FontSpec::mono_medium(ui.f(11.5)),
        ),
    };
    let (_, lh) = dwrite::measure(&label, &label_spec);
    let ly = swatch.y as f32 + (swatch.h as f32 - lh) / 2.0;
    dwrite::draw(
        pixmap,
        Point::new((swatch.x + swatch.w + ui.px(6.0)) as f32, ly),
        &label,
        &label_spec,
        label_color,
        Transform::identity(),
    );

    // 行 3：快捷键提示（C 复制色值 · Shift 切格式）
    let row3_y = fy + ui.px(38.0);
    let hint_spec = FontSpec::ui(ui.f(10.0));
    let avail = (right_x - inner_x) as f32;
    let hint = if dwrite::measure("C 复制色值 · Shift 切格式", &hint_spec).0 <= avail {
        "C 复制色值 · Shift 切格式"
    } else {
        "C 复制 · Shift"
    };
    dwrite::draw(
        pixmap,
        Point::new(inner_x as f32, row3_y as f32),
        hint,
        &hint_spec,
        p.text_dim,
        Transform::identity(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_color_hex_and_rgb() {
        let rgb = [217, 119, 87];
        assert_eq!(format_color(rgb, ColorFmt::Hex), "#D97757");
        assert_eq!(format_color(rgb, ColorFmt::HexLower), "#d97757");
        assert_eq!(format_color(rgb, ColorFmt::Rgb), "rgb(217, 119, 87)");
        assert!(format_color(rgb, ColorFmt::Hsl).starts_with("hsl(15, "));
        assert!(format_color(rgb, ColorFmt::Hsv).starts_with("hsv(15, "));
        assert_eq!(format_color([255, 0, 0], ColorFmt::Cmyk), "cmyk(0%, 100%, 100%, 0%)");
        assert_eq!(format_color([0, 0, 0], ColorFmt::Cmyk), "cmyk(0%, 0%, 0%, 100%)");
        assert!(format_color(rgb, ColorFmt::Oklch).starts_with("oklch(0."));
        // Shift 完整循环 7 种格式后回到 Hex
        let mut f = ColorFmt::Hex;
        for _ in 0..7 {
            f = f.toggle();
        }
        assert_eq!(f, ColorFmt::Hex);
    }

    #[test]
    fn sample_rgb_clamps_bounds() {
        let mut pm = Pixmap::new(4, 4).unwrap();
        pm.fill(tiny_skia::Color::from_rgba8(12, 34, 56, 255));
        assert_eq!(sample_rgb(&pm, -10, -5), [12, 34, 56]);
        assert_eq!(sample_rgb(&pm, 99, 99), [12, 34, 56]);
    }

    #[test]
    fn card_rect_stays_inside_screen_at_all_corners() {
        let ui = Ui::from_dpi(96);
        let (vw, vh) = (1920, 1080);
        for (cx, cy) in [(0, 0), (1919, 0), (0, 1079), (1919, 1079), (960, 540)] {
            let r = card_rect(cx, cy, vw, vh, ui);
            assert!(r.x >= 0 && r.x + r.w <= vw, "越界 x: {r:?} @ ({cx},{cy})");
            assert!(r.y >= 0 && r.y + r.h <= vh, "越界 y: {r:?} @ ({cx},{cy})");
        }
        // 右下角必须向左上翻转，不挡住光标
        let br = card_rect(1910, 1070, vw, vh, ui);
        assert!(br.x + br.w < 1910 && br.y + br.h < 1070, "右下角应翻转: {br:?}");
    }

    #[test]
    fn draw_renders_visible_card() {
        let ui = Ui::from_dpi(96);
        let mut orig = Pixmap::new(400, 300).unwrap();
        orig.fill(tiny_skia::Color::from_rgba8(40, 80, 120, 255));
        let mut disp = Pixmap::new(400, 300).unwrap();
        disp.fill(tiny_skia::Color::BLACK);
        let mag = Magnifier {
            cursor: Some((50, 50)),
            rect: Some(card_rect(50, 50, 400, 300, ui)),
            ..Default::default()
        };
        draw(&mut disp, &orig, &mag, (0, 0), &crate::theme::DARK, ui);
        let r = mag.rect.unwrap();
        let px = disp.pixel((r.x + r.w / 2) as u32, (r.y + 40) as u32).unwrap();
        assert!(px.blue() > 80, "放大镜中心应绘出采样像素色");
    }

    #[test]
    fn center_bands_tint_axes_but_leave_center_pixel_pure() {
        let ui = Ui::from_dpi(96);
        let mut orig = Pixmap::new(400, 300).unwrap();
        // 纯中性冷蓝灰底，便于明确区分暖陶土高亮带与未染色原色格
        orig.fill(tiny_skia::Color::from_rgba8(60, 100, 140, 255));
        let mut disp = Pixmap::new(400, 300).unwrap();
        disp.fill(tiny_skia::Color::BLACK);

        let mag = Magnifier {
            cursor: Some((50, 50)),
            rect: Some(card_rect(50, 50, 400, 300, ui)),
            ..Default::default()
        };
        draw(&mut disp, &orig, &mag, (0, 0), &crate::theme::DARK, ui);

        let card = mag.rect.unwrap();
        let cell = ui.px(CELL_BASE).max(6);
        let pad = ui.px(PAD_BASE);
        let grid_px = cell * GRID;
        let gx0 = card.x + (card.w - grid_px) / 2;
        let gy0 = card.y + pad;

        let px_at = |dx: i32, dy: i32| {
            let x = (gx0 + (dx + HALF) * cell + cell / 2) as u32;
            let y = (gy0 + (dy + HALF) * cell + cell / 2) as u32;
            let p = disp.pixel(x, y).unwrap();
            (p.red(), p.green(), p.blue())
        };

        // 中心采样像素内部必须保持 100% 原色不染色
        assert_eq!(px_at(0, 0), (60, 100, 140), "中心像素格内部不应被十字带染色");
        // 非十字轴角落像素保持原色
        assert_eq!(px_at(-3, -3), (60, 100, 140), "角落像素格不应被十字带染色");
        // 中心行与中心列四臂像素应叠有纯中性光学高亮带（各通道均衡抬升，无色偏污染）
        for (dx, dy) in [(-3, 0), (3, 0), (0, -3), (0, 3)] {
            let (r, g, b) = px_at(dx, dy);
            assert!(
                r > 95 && g > 125 && b > 155,
                "中心十字带 ({dx},{dy}) 应呈现中性提亮带：got r={r}, g={g}, b={b}"
            );
        }
    }

    #[test]
    #[ignore]
    fn magnifier_visual_dump() {
        let dir = std::env::temp_dir().join("loupe-visual-qa");
        let _ = std::fs::create_dir_all(&dir);
        let ui = Ui::from_dpi(96);
        let mut orig = Pixmap::new(360, 260).unwrap();
        for y in 0..260u32 {
            for x in 0..360u32 {
                let off = ((y * 360 + x) * 4) as usize;
                let r = ((x * 255) / 360) as u8;
                let g = ((y * 255) / 260) as u8;
                let b = if ((x / 8) + (y / 8)) % 2 == 0 { 220 } else { 90 };
                orig.data_mut()[off..off + 4].copy_from_slice(&[r, g, b, 255]);
            }
        }
        for (name, palette) in [("light", &crate::theme::LIGHT), ("dark", &crate::theme::DARK)] {
            let mut disp = orig.clone();
            let mag = Magnifier {
                cursor: Some((80, 60)),
                rect: Some(card_rect(80, 60, 360, 260, ui)),
                ..Default::default()
            };
            draw(&mut disp, &orig, &mag, (0, 0), palette, ui);
            let path = dir.join(format!("magnifier-{name}.png"));
            std::fs::write(&path, disp.encode_png().expect("png")).expect("写入 dump");
            eprintln!("已输出 {path:?}");
        }
    }
}
