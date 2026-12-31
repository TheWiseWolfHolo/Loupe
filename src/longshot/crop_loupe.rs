// SPDX-License-Identifier: GPL-3.0-only
//! 长截图 1:1 全分辨率裁切放大镜：在预览条内侧弹出非激活、鼠标穿透的分层卡片，
//! 以真实 1:1 物理像素展示当前裁切缝上下（横向模式为左右）的高清画面，
//! 协助用户做 1px 精度收边并支持宽图沿次轴自由平移检视。

use std::mem::size_of;

use tiny_skia::{FillRule, PathBuilder, Pixmap, Rect, Stroke, Transform};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    DeleteDC, DeleteObject, GetMonitorInfoW, HBITMAP, HDC, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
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

use super::super::present::{premul_bgra, present_at};
use super::super::session::{CropBand, Session};
use super::CropEdge;

/// 放大镜窗口类名。
const CLASS: windows::core::PCWSTR = w!("loupe.longshot.crop_loupe");
/// 纵向长图放大镜 1:1 视口基准尺寸（物理像素，保持精确 1:1 原图呈现）。
pub const VERT_WELL_W: u32 = 440;
pub const VERT_WELL_H: u32 = 160;
/// 横向长图放大镜 1:1 视口基准尺寸（物理像素，对称呈现竖直裁切缝）。
pub const HORIZ_WELL_W: u32 = 168;
pub const HORIZ_WELL_H: u32 = 360;
/// 卡片外边距与预览窗之间的间距基准值（经 `Ui` 缩放）。
const GAP_BASE: f32 = 10.0;
/// 卡片圆角半径基准值。
const CARD_RADIUS_BASE: f32 = 10.0;
/// 卡片四边留白基准值（底部与右侧兼作 2px 平移指示条容器）。
const CARD_PAD_BASE: f32 = 8.0;
/// 纵向单行标题栏高度基准值。
const HEADER_H_BASE: f32 = 28.0;
/// 横向双行标题栏高度基准值（首行主读数与精调徽标，次行净宽读数）。
const HORIZ_HEADER_H_BASE: f32 = 44.0;
/// 标题栏陶土圆点半径基准值。
const DOT_R_BASE: f32 = 3.0;
/// 裁切端内向三角指示标半底高（像素）。
const CHEVRON_HALF: f32 = 4.0;
/// 裁切端内向三角指示标深度（像素）。
const CHEVRON_DEPTH: f32 = 4.5;
/// 被裁除一侧叠加的暖深色半透明遮罩 `rgba(20, 20, 19, 136)`。
const CUT_VEIL: [u8; 4] = [20, 20, 19, 136];

/// 放大镜单次渲染布局参数（供布局计算、渲染与单测共用）。
#[derive(Debug, Clone, Copy)]
pub struct LoupeLayout {
    pub card_w: u32,
    pub card_h: u32,
    pub well_x: i32,
    pub well_y: i32,
    pub well_w: u32,
    pub well_h: u32,
    pub pad: i32,
    pub header_h: i32,
}

/// 裁切放大镜绘制输入参数。
#[derive(Debug, Clone, Copy)]
pub struct RenderOpts {
    /// 次轴聚焦归一化位置 `[0.0, 1.0]`（纵向长图控制水平平移，横向长图控制垂直平移）。
    pub focus_frac: f32,
    /// 是否处于 `Shift` 1:1 逐像素精调状态（标题栏点亮暖陶土 `1px 精调` 徽标）。
    pub shift_fine: bool,
    /// 可选屏幕边界上限，避免极小分辨率下卡片越屏。
    pub max_card_w: u32,
    pub max_card_h: u32,
}

impl Default for RenderOpts {
    fn default() -> Self {
        Self {
            focus_frac: 0.5,
            shift_fine: false,
            max_card_w: u32::MAX,
            max_card_h: u32::MAX,
        }
    }
}

/// 按方向、DPI 缩放与屏幕上限计算放大镜卡片与 1:1 像素井的几何布局。
pub fn compute_layout(horizontal: bool, ui: Ui, max_card_w: u32, max_card_h: u32) -> LoupeLayout {
    let pad = ui.px(CARD_PAD_BASE).max(6);
    let header_h = if horizontal {
        ui.px(HORIZ_HEADER_H_BASE)
    } else {
        ui.px(HEADER_H_BASE)
    };
    let min_header_inner_w = header_min_inner_width(horizontal, ui);
    let (base_w, base_h) = if horizontal {
        (HORIZ_WELL_W.max(min_header_inner_w), HORIZ_WELL_H)
    } else {
        (VERT_WELL_W.max(min_header_inner_w), VERT_WELL_H)
    };

    let avail_w = max_card_w.saturating_sub((pad * 2) as u32).max(120);
    let avail_h = max_card_h.saturating_sub((header_h + pad) as u32).max(96);
    // 沿裁切主轴保证偶数像素，确保中央裁切基准线精准对齐像素网格
    let mut well_w = base_w.min(avail_w);
    let mut well_h = base_h.min(avail_h);
    if horizontal && well_w % 2 != 0 && well_w > 2 {
        well_w -= 1;
    }
    if !horizontal && well_h % 2 != 0 && well_h > 2 {
        well_h -= 1;
    }

    let card_w = well_w + (pad * 2) as u32;
    let card_h = header_h as u32 + well_h + pad as u32;
    LoupeLayout {
        card_w,
        card_h,
        well_x: pad,
        well_y: header_h,
        well_w,
        well_h,
        pad,
        header_h,
    }
}

/// 估算高 DPI 下标题栏不拥挤所需的最小内宽。
fn header_min_inner_width(horizontal: bool, ui: Ui) -> u32 {
    let primary_spec = dwrite::FontSpec::mono_medium(ui.f(12.0));
    let badge_spec = dwrite::FontSpec::ui_medium(ui.f(10.5));
    let dot_d = ui.f(DOT_R_BASE) * 2.0 + ui.f(6.0);
    let (pw, _) = dwrite::measure("顶裁 9999 px", &primary_spec);
    let (bw, _) = dwrite::measure("1px 精调", &badge_spec);
    let badge_total = bw.ceil() + ui.f(12.0);
    if horizontal {
        // 横向双行标题：首行只需放得下主读数与精调徽标
        let line1 = dot_d + pw + ui.f(8.0) + badge_total + ui.f(4.0);
        line1.ceil() as u32
    } else {
        let dim_spec = dwrite::FontSpec::mono(ui.f(11.0));
        let (dw, _) = dwrite::measure("净高 29999 px", &dim_spec);
        let line = dot_d + pw + ui.f(14.0) + badge_total + ui.f(8.0) + dw + ui.f(4.0);
        line.ceil() as u32
    }
}

/// 提取与当前放大镜尺寸匹配的半跨度（像素行数或列数）。
pub fn band_half_span(layout: &LoupeLayout, horizontal: bool) -> u32 {
    let span = if horizontal { layout.well_w } else { layout.well_h };
    (span / 2).max(1)
}

/// 计算放大镜窗口屏幕坐标：锚定在预览窗内侧（预览窗靠右则居左，靠左则居右），
/// 垂直方向对齐当前裁切缝 `seam_screen_pos.1`，并严格钳位在屏幕工作区内（保留 10px 间距）。
pub fn compute_loupe_rect(
    preview_rect: SelRect,
    seam_screen_pos: (i32, i32),
    loupe_w: i32,
    loupe_h: i32,
    screen: SelRect,
    ui: Ui,
) -> SelRect {
    let gap = ui.px(GAP_BASE);
    let margin = ui.px(GAP_BASE);
    let min_x = screen.x + margin;
    let max_x = screen.x + screen.w - margin - loupe_w;
    let min_y = screen.y + margin;
    let max_y = screen.y + screen.h - margin - loupe_h;

    let preview_cx = preview_rect.x + preview_rect.w / 2;
    let screen_cx = screen.x + screen.w / 2;
    let preview_on_right = preview_cx >= screen_cx;

    let left_x = preview_rect.x - gap - loupe_w;
    let right_x = preview_rect.x + preview_rect.w + gap;

    let (preferred, fallback) = if preview_on_right {
        (left_x, right_x)
    } else {
        (right_x, left_x)
    };
    let fits_x = |cand: i32| cand >= min_x && cand + loupe_w <= screen.x + screen.w - margin;
    let x = if fits_x(preferred) {
        preferred
    } else if fits_x(fallback) {
        fallback
    } else if max_x >= min_x {
        preferred.clamp(min_x, max_x)
    } else {
        screen.x.max(screen.x + (screen.w - loupe_w) / 2)
    };

    let desired_y = seam_screen_pos.1 - loupe_h / 2;
    let y = if max_y >= min_y {
        desired_y.clamp(min_y, max_y)
    } else {
        screen.y.max(screen.y + (screen.h - loupe_h) / 2)
    };

    SelRect {
        x,
        y,
        w: loupe_w,
        h: loupe_h,
    }
}

/// 渲染 1:1 全分辨率裁切放大镜卡片（纯 CPU 绘制，零缩放失真）。
pub fn render_crop_loupe(band: &CropBand, opts: RenderOpts, ui: Ui, p: &Palette) -> Option<(Pixmap, LoupeLayout)> {
    if band.total_extent == 0 || band.width == 0 || band.height == 0 {
        return None;
    }
    let layout = compute_layout(band.horizontal, ui, opts.max_card_w, opts.max_card_h);
    let mut pixmap = Pixmap::new(layout.card_w, layout.card_h)?;

    // 1. 外卡片容器（10px 圆角 + 1px 边框）
    let card_rect = SelRect {
        x: 0,
        y: 0,
        w: layout.card_w as i32,
        h: layout.card_h as i32,
    };
    rounded_rect(&mut pixmap, card_rect, ui.f(CARD_RADIUS_BASE), p.bg, Some(p.border));

    // 2. 顶部暖色标题栏（精确像素读数 + 净尺寸 + Shift 精调徽标）
    draw_header(&mut pixmap, &layout, band, opts.shift_fine, ui, p);

    // 3. 1:1 像素井底垫（用于画布边界外与窄图留白，区分纯白页面与裁剪阴影）
    let is_dark = p.bg[0] < 128;
    let well_matte = if is_dark {
        [24, 24, 22, 255]
    } else {
        [232, 229, 221, 255]
    };
    if let Some(wr) = Rect::from_xywh(
        layout.well_x as f32,
        layout.well_y as f32,
        layout.well_w as f32,
        layout.well_h as f32,
    ) {
        pixmap.fill_rect(wr, &paint_of(well_matte), Transform::identity(), None);
    }

    // 4. 逐像素写入真实 1:1 原图像素：保留侧 100% 原始像素，裁除侧叠暖深色半透明遮罩
    let focus = opts.focus_frac.clamp(0.0, 1.0);
    let show_pan_bar = blit_native_band(&mut pixmap, &layout, band, focus, well_matte);

    // 5. 1px 暖陶土裁切基准线（贴合裁除侧边界像素，不遮挡任何 1px 保留内容）+ 两侧 4px 内向三角标
    draw_cut_reticle(&mut pixmap, &layout, band, p.accent);

    // 6. 1px 像素井细内框（绘于像素井外扩 1px，避免侵占最外圈原图像素）
    let well_outline = SelRect {
        x: layout.well_x - 1,
        y: layout.well_y - 1,
        w: layout.well_w as i32 + 2,
        h: layout.well_h as i32 + 2,
    };
    if let Some(path) = rounded_path(well_outline, 2.0) {
        let stroke = Stroke {
            width: 1.0,
            ..Default::default()
        };
        pixmap.stroke_path(&path, &paint_of(p.border), &stroke, Transform::identity(), None);
    }

    // 7. 宽图/高图平移时，在像素井外缘绘制 2px 平移进度指示条
    if show_pan_bar {
        draw_pan_indicator(&mut pixmap, &layout, band, focus, p);
    }

    Some((pixmap, layout))
}

/// 绘制标题栏：左置陶土点 + 等宽中等字重裁剪读数，右置净尺寸与 `1px 精调` 徽标。
fn draw_header(pixmap: &mut Pixmap, layout: &LoupeLayout, band: &CropBand, shift_fine: bool, ui: Ui, p: &Palette) {
    let (edge_label, net_label) = match (band.horizontal, band.is_start_edge) {
        (false, true) => ("顶裁", "净高"),
        (false, false) => ("底裁", "净高"),
        (true, true) => ("左裁", "净宽"),
        (true, false) => ("右裁", "净宽"),
    };
    let primary = format!("{edge_label} {} px", band.cut_px);
    let net_text = format!("{net_label} {} px", band.net_extent);
    let primary_spec = dwrite::FontSpec::mono_medium(ui.f(12.0));
    let net_spec = dwrite::FontSpec::mono(ui.f(11.0));
    let badge_spec = dwrite::FontSpec::ui_medium(ui.f(10.5));

    let pad_x = layout.pad as f32 + ui.f(2.0);
    let right_edge = layout.card_w as f32 - pad_x;
    let dot_r = ui.f(DOT_R_BASE);
    let dot_cx = pad_x + dot_r;
    let row1_h = if band.horizontal {
        ui.f(24.0)
    } else {
        layout.header_h as f32
    };
    let row1_cy = row1_h / 2.0;

    // 陶土指示点
    let mut pb = PathBuilder::new();
    pb.push_circle(dot_cx, row1_cy, dot_r);
    if let Some(circle) = pb.finish() {
        pixmap.fill_path(
            &circle,
            &paint_of(p.accent),
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }

    // 左侧精确像素读数
    let (_, ph) = dwrite::measure(&primary, &primary_spec);
    let primary_x = dot_cx + dot_r + ui.f(6.0);
    dwrite::draw(
        pixmap,
        Point::new(primary_x, (row1_h - ph) / 2.0),
        &primary,
        &primary_spec,
        p.text,
        Transform::identity(),
    );

    if band.horizontal {
        // 横向窄卡：首行右侧放 `1px 精调` 徽标，次行放 `净宽` 读数，避免文字拥挤
        if shift_fine {
            draw_shift_badge(pixmap, right_edge, row1_cy, &badge_spec, ui, p);
        }
        let (_, nh) = dwrite::measure(&net_text, &net_spec);
        let row2_y = row1_h + ((layout.header_h as f32 - row1_h) - nh) / 2.0 - ui.f(1.0);
        dwrite::draw(
            pixmap,
            Point::new(pad_x, row2_y),
            &net_text,
            &net_spec,
            p.text_dim,
            Transform::identity(),
        );
    } else {
        // 纵向宽卡：右侧依次排净高读数与 `1px 精调` 徽标
        let (nw, nh) = dwrite::measure(&net_text, &net_spec);
        let net_x = right_edge - nw;
        dwrite::draw(
            pixmap,
            Point::new(net_x, (row1_h - nh) / 2.0),
            &net_text,
            &net_spec,
            p.text_dim,
            Transform::identity(),
        );
        if shift_fine {
            draw_shift_badge(pixmap, net_x - ui.f(8.0), row1_cy, &badge_spec, ui, p);
        }
    }
}

/// 在指定右边界处绘制紧凑的暖陶土 `1px 精调` 徽标胶囊。
fn draw_shift_badge(pixmap: &mut Pixmap, right_x: f32, center_y: f32, spec: &dwrite::FontSpec, ui: Ui, p: &Palette) {
    let text = "1px 精调";
    let (tw, th) = dwrite::measure(text, spec);
    let px = ui.px(5.0);
    let py = ui.px(1.5);
    let bw = tw.ceil() as i32 + px * 2;
    let bh = th.ceil() as i32 + py * 2;
    let bx = (right_x - bw as f32).round() as i32;
    let by = (center_y - bh as f32 / 2.0).round() as i32;
    let pill = SelRect {
        x: bx,
        y: by,
        w: bw,
        h: bh,
    };
    rounded_rect(pixmap, pill, ui.f(4.0), p.accent_soft, Some(p.accent));
    dwrite::draw(
        pixmap,
        Point::new(bx as f32 + (bw as f32 - tw) / 2.0, by as f32 + (bh as f32 - th) / 2.0),
        text,
        spec,
        p.accent_text,
        Transform::identity(),
    );
}

/// 按源像素与背景底垫合成不透明像素；不透明源像素直通零改动。
#[inline]
fn opaque_over(px: [u8; 4], bg: [u8; 4]) -> [u8; 4] {
    if px[3] == 255 {
        px
    } else {
        let a = u32::from(px[3]);
        let inv = 255 - a;
        [
            ((u32::from(px[0]) * a + u32::from(bg[0]) * inv + 127) / 255) as u8,
            ((u32::from(px[1]) * a + u32::from(bg[1]) * inv + 127) / 255) as u8,
            ((u32::from(px[2]) * a + u32::from(bg[2]) * inv + 127) / 255) as u8,
            255,
        ]
    }
}

/// 在像素上叠加被裁除一侧的暖深色半透明遮罩。
#[inline]
fn apply_cut_veil(px: [u8; 4]) -> [u8; 4] {
    let a = u32::from(CUT_VEIL[3]);
    let inv = 255 - a;
    [
        ((u32::from(px[0]) * inv + u32::from(CUT_VEIL[0]) * a + 127) / 255) as u8,
        ((u32::from(px[1]) * inv + u32::from(CUT_VEIL[1]) * a + 127) / 255) as u8,
        ((u32::from(px[2]) * inv + u32::from(CUT_VEIL[2]) * a + 127) / 255) as u8,
        255,
    ]
}

/// 把 `CropBand` 按真实 1:1 物理像素写入像素井，返回是否需要显示次轴平移指示条。
fn blit_native_band(pixmap: &mut Pixmap, layout: &LoupeLayout, band: &CropBand, focus: f32, matte: [u8; 4]) -> bool {
    let expected = (band.width as usize)
        .saturating_mul(band.height as usize)
        .saturating_mul(4);
    if band.width == 0 || band.height == 0 || band.rgba.len() < expected {
        return false;
    }
    let pm_w = pixmap.width() as usize;
    let dst = pixmap.data_mut();
    let well_x = layout.well_x;
    let well_y = layout.well_y;
    let well_w = layout.well_w as i32;
    let well_h = layout.well_h as i32;

    if !band.horizontal {
        let (src_x0, dst_x0, copy_w, show_pan) = if band.width <= layout.well_w {
            (0u32, well_x + (well_w - band.width as i32) / 2, band.width, false)
        } else {
            let max_scroll = band.width - layout.well_w;
            let sx = ((max_scroll as f32) * focus).round().clamp(0.0, max_scroll as f32) as u32;
            (sx, well_x, layout.well_w, true)
        };
        let seam_y = well_y + well_h / 2;
        let band_origin_y = seam_y - band.cut_offset;
        let src_stride = band.width as usize * 4;
        for by in 0..band.height {
            let wy = band_origin_y + by as i32;
            if wy < well_y || wy >= well_y + well_h {
                continue;
            }
            let is_removed = if band.is_start_edge {
                (by as i32) < band.cut_offset
            } else {
                (by as i32) >= band.cut_offset
            };
            let src_row = by as usize * src_stride + src_x0 as usize * 4;
            let dst_row = (wy as usize * pm_w + dst_x0 as usize) * 4;
            for x in 0..copy_w as usize {
                let so = src_row + x * 4;
                let doff = dst_row + x * 4;
                let base = opaque_over(
                    [band.rgba[so], band.rgba[so + 1], band.rgba[so + 2], band.rgba[so + 3]],
                    matte,
                );
                let out = if is_removed { apply_cut_veil(base) } else { base };
                dst[doff..doff + 4].copy_from_slice(&out);
            }
        }
        show_pan
    } else {
        let (src_y0, dst_y0, copy_h, show_pan) = if band.height <= layout.well_h {
            (0u32, well_y + (well_h - band.height as i32) / 2, band.height, false)
        } else {
            let max_scroll = band.height - layout.well_h;
            let sy = ((max_scroll as f32) * focus).round().clamp(0.0, max_scroll as f32) as u32;
            (sy, well_y, layout.well_h, true)
        };
        let seam_x = well_x + well_w / 2;
        let band_origin_x = seam_x - band.cut_offset;
        let src_stride = band.width as usize * 4;
        for dy in 0..copy_h {
            let sy = src_y0 + dy;
            let wy = dst_y0 + dy as i32;
            let src_row = sy as usize * src_stride;
            let dst_row = wy as usize * pm_w;
            for bx in 0..band.width {
                let wx = band_origin_x + bx as i32;
                if wx < well_x || wx >= well_x + well_w {
                    continue;
                }
                let is_removed = if band.is_start_edge {
                    (bx as i32) < band.cut_offset
                } else {
                    (bx as i32) >= band.cut_offset
                };
                let so = src_row + bx as usize * 4;
                let doff = (dst_row + wx as usize) * 4;
                let base = opaque_over(
                    [band.rgba[so], band.rgba[so + 1], band.rgba[so + 2], band.rgba[so + 3]],
                    matte,
                );
                let out = if is_removed { apply_cut_veil(base) } else { base };
                dst[doff..doff + 4].copy_from_slice(&out);
            }
        }
        show_pan
    }
}

/// 计算 1px 暖陶土裁切线在像素图内的精确坐标（始终贴在裁除侧边缘，保证保留侧像素 100% 完整）。
pub fn cut_line_coord(layout: &LoupeLayout, horizontal: bool, is_start_edge: bool) -> i32 {
    if !horizontal {
        let seam_y = layout.well_y + layout.well_h as i32 / 2;
        let raw = if is_start_edge { seam_y - 1 } else { seam_y };
        raw.clamp(layout.well_y, layout.well_y + layout.well_h as i32 - 1)
    } else {
        let seam_x = layout.well_x + layout.well_w as i32 / 2;
        let raw = if is_start_edge { seam_x - 1 } else { seam_x };
        raw.clamp(layout.well_x, layout.well_x + layout.well_w as i32 - 1)
    }
}

/// 绘制 1px 暖陶土裁切基准线与像素井两端 4px 内向三角标。
fn draw_cut_reticle(pixmap: &mut Pixmap, layout: &LoupeLayout, band: &CropBand, accent: [u8; 4]) {
    let paint = paint_of(accent);
    let line = cut_line_coord(layout, band.horizontal, band.is_start_edge);
    if !band.horizontal {
        if let Some(r) = Rect::from_xywh(layout.well_x as f32, line as f32, layout.well_w as f32, 1.0) {
            pixmap.fill_rect(r, &paint, Transform::identity(), None);
        }
        let cy = line as f32 + 0.5;
        let lx = layout.well_x as f32;
        let rx = (layout.well_x + layout.well_w as i32) as f32;
        fill_triangle(
            pixmap,
            (lx, cy - CHEVRON_HALF),
            (lx + CHEVRON_DEPTH, cy),
            (lx, cy + CHEVRON_HALF),
            &paint,
        );
        fill_triangle(
            pixmap,
            (rx, cy - CHEVRON_HALF),
            (rx - CHEVRON_DEPTH, cy),
            (rx, cy + CHEVRON_HALF),
            &paint,
        );
    } else {
        if let Some(r) = Rect::from_xywh(line as f32, layout.well_y as f32, 1.0, layout.well_h as f32) {
            pixmap.fill_rect(r, &paint, Transform::identity(), None);
        }
        let cx = line as f32 + 0.5;
        let ty = layout.well_y as f32;
        let by = (layout.well_y + layout.well_h as i32) as f32;
        fill_triangle(
            pixmap,
            (cx - CHEVRON_HALF, ty),
            (cx, ty + CHEVRON_DEPTH),
            (cx + CHEVRON_HALF, ty),
            &paint,
        );
        fill_triangle(
            pixmap,
            (cx - CHEVRON_HALF, by),
            (cx, by - CHEVRON_DEPTH),
            (cx + CHEVRON_HALF, by),
            &paint,
        );
    }
}

fn fill_triangle(pixmap: &mut Pixmap, a: (f32, f32), b: (f32, f32), c: (f32, f32), paint: &tiny_skia::Paint<'_>) {
    let mut pb = PathBuilder::new();
    pb.move_to(a.0, a.1);
    pb.line_to(b.0, b.1);
    pb.line_to(c.0, c.1);
    pb.close();
    if let Some(path) = pb.finish() {
        pixmap.fill_path(&path, paint, FillRule::Winding, Transform::identity(), None);
    }
}

/// 在像素井外侧边缘绘制 2px 平移位置指示条（垂直居中于外框留白，避开外卡圆角，不遮挡原图像素）。
fn draw_pan_indicator(pixmap: &mut Pixmap, layout: &LoupeLayout, band: &CropBand, focus: f32, p: &Palette) {
    let track_paint = paint_of(p.divider);
    let thumb_paint = paint_of([p.accent[0], p.accent[1], p.accent[2], 215]);
    let inset = 4.0f32;
    if !band.horizontal {
        let track_y = (layout.well_y + layout.well_h as i32 + 3).min(layout.card_h as i32 - 3);
        let track_x = layout.well_x as f32 + inset;
        let tw = (layout.well_w as f32 - inset * 2.0).max(24.0);
        if let Some(tr) = Rect::from_xywh(track_x, track_y as f32, tw, 2.0) {
            pixmap.fill_rect(tr, &track_paint, Transform::identity(), None);
        }
        let thumb_w = ((layout.well_w as f32 / band.width.max(1) as f32) * tw).clamp(24.0, tw);
        let thumb_x = track_x + focus * (tw - thumb_w);
        if let Some(tb) = Rect::from_xywh(thumb_x, track_y as f32, thumb_w, 2.0) {
            pixmap.fill_rect(tb, &thumb_paint, Transform::identity(), None);
        }
    } else {
        let track_x = (layout.well_x + layout.well_w as i32 + 3).min(layout.card_w as i32 - 3);
        let track_y = layout.well_y as f32 + inset;
        let th = (layout.well_h as f32 - inset * 2.0).max(24.0);
        if let Some(tr) = Rect::from_xywh(track_x as f32, track_y, 2.0, th) {
            pixmap.fill_rect(tr, &track_paint, Transform::identity(), None);
        }
        let thumb_h = ((layout.well_h as f32 / band.height.max(1) as f32) * th).clamp(24.0, th);
        let thumb_y = track_y + focus * (th - thumb_h);
        if let Some(tb) = Rect::from_xywh(track_x as f32, thumb_y, 2.0, thumb_h) {
            pixmap.fill_rect(tb, &thumb_paint, Transform::identity(), None);
        }
    }
}

/// 放大镜窗口过程：不拦截任何消息，保持非激活与鼠标穿透。
unsafe extern "system" fn loupe_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// 1:1 裁切放大镜独立分层窗口（懒创建、非激活、鼠标穿透、DWM 抓屏隔离）。
pub struct CropLoupe {
    hwnd: HWND,
    mem_dc: HDC,
    dib_bmp: HBITMAP,
    dib_bits: *mut u8,
    buf_w: i32,
    buf_h: i32,
    visible: bool,
}

impl CropLoupe {
    /// 创建（初始隐藏）放大镜分层窗口。
    pub fn spawn(hinstance: HINSTANCE) -> Option<Self> {
        unsafe {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(loupe_wndproc),
                hInstance: hinstance,
                lpszClassName: CLASS,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
                CLASS,
                w!(""),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(hinstance),
                None,
            )
            .ok()?;
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
            Some(Self {
                hwnd,
                mem_dc: HDC::default(),
                dib_bmp: HBITMAP::default(),
                dib_bits: std::ptr::null_mut(),
                buf_w: 0,
                buf_h: 0,
                visible: false,
            })
        }
    }

    /// 提取指定裁切边 1:1 原图条带并刷新放大镜内容与位置。
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        session: &Session,
        edge: CropEdge,
        preview_rect: SelRect,
        seam_screen_pos: (i32, i32),
        focus_frac: f32,
        shift_fine: bool,
        ui: Ui,
        palette: &Palette,
    ) {
        let screen = monitor_work_area_at((preview_rect.x + preview_rect.w / 2, preview_rect.y + preview_rect.h / 2));
        let margin = ui.px(GAP_BASE);
        let max_card_w = (screen.w - margin * 2).max(160) as u32;
        let max_card_h = (screen.h - margin * 2).max(160) as u32;
        let horizontal = session.horizontal();
        let layout = compute_layout(horizontal, ui, max_card_w, max_card_h);
        let half_span = band_half_span(&layout, horizontal);
        let Some(band) = session.crop_loupe_band(edge, half_span) else {
            self.hide();
            return;
        };
        let opts = RenderOpts {
            focus_frac,
            shift_fine,
            max_card_w,
            max_card_h,
        };
        let Some((pixmap, final_layout)) = render_crop_loupe(&band, opts, ui, palette) else {
            self.hide();
            return;
        };
        let w = final_layout.card_w as i32;
        let h = final_layout.card_h as i32;
        if !self.ensure_surface(w, h) {
            return;
        }
        let rect = compute_loupe_rect(preview_rect, seam_screen_pos, w, h, screen, ui);
        let bgra = premul_bgra(pixmap.data());
        unsafe {
            std::ptr::copy_nonoverlapping(bgra.as_ptr(), self.dib_bits, bgra.len());
            present_at(self.hwnd, self.mem_dc, rect.x, rect.y, rect.w, rect.h);
            if !self.visible {
                let _ = SetWindowPos(
                    self.hwnd,
                    Some(HWND_TOPMOST),
                    rect.x,
                    rect.y,
                    rect.w,
                    rect.h,
                    SWP_SHOWWINDOW | SWP_NOACTIVATE,
                );
                self.visible = true;
            }
        }
    }

    /// 隐藏放大镜窗口（不销毁，便于高频交互复用）。
    pub fn hide(&mut self) {
        if self.visible {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
            self.visible = false;
        }
    }

    fn ensure_surface(&mut self, w: i32, h: i32) -> bool {
        if w <= 0 || h <= 0 {
            return false;
        }
        if self.buf_w == w && self.buf_h == h && !self.dib_bits.is_null() {
            return true;
        }
        let Ok((dc, bmp, bits)) = create_dib_surface(w as u32, h as u32) else {
            return false;
        };
        self.release_surface();
        self.mem_dc = dc;
        self.dib_bmp = bmp;
        self.dib_bits = bits;
        self.buf_w = w;
        self.buf_h = h;
        true
    }

    fn release_surface(&mut self) {
        unsafe {
            if !self.dib_bmp.0.is_null() {
                let _ = DeleteObject(self.dib_bmp.into());
                self.dib_bmp = HBITMAP::default();
            }
            if !self.mem_dc.0.is_null() {
                let _ = DeleteDC(self.mem_dc);
                self.mem_dc = HDC::default();
            }
        }
        self.dib_bits = std::ptr::null_mut();
        self.buf_w = 0;
        self.buf_h = 0;
    }
}

impl Drop for CropLoupe {
    fn drop(&mut self) {
        unsafe {
            if !self.hwnd.0.is_null() {
                let _ = DestroyWindow(self.hwnd);
                self.hwnd = HWND::default();
            }
        }
        self.release_surface();
    }
}

/// 获取指定屏幕坐标所在显示器的工作区矩形，失败时回退虚拟屏幕。
fn monitor_work_area_at(pos: (i32, i32)) -> SelRect {
    unsafe {
        let pt = POINT { x: pos.0, y: pos.1 };
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        if !mon.0.is_null() {
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(mon, &mut info).as_bool() {
                let rc = info.rcWork;
                let w = rc.right - rc.left;
                let h = rc.bottom - rc.top;
                if w > 0 && h > 0 {
                    return SelRect {
                        x: rc.left,
                        y: rc.top,
                        w,
                        h,
                    };
                }
            }
        }
        SelRect {
            x: GetSystemMetrics(SM_XVIRTUALSCREEN),
            y: GetSystemMetrics(SM_YVIRTUALSCREEN),
            w: GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
            h: GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ui_100() -> Ui {
        Ui::from_dpi(96)
    }

    fn px_at(pm: &Pixmap, x: i32, y: i32) -> [u8; 4] {
        let o = ((y as u32 * pm.width() + x as u32) * 4) as usize;
        [pm.data()[o], pm.data()[o + 1], pm.data()[o + 2], pm.data()[o + 3]]
    }

    #[test]
    fn render_crop_loupe_preserves_kept_pixels_dims_cut_side_and_draws_terracotta_line() {
        let (w, h) = (440u32, 160u32);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        // 上半（待裁）涂亮绿 [120, 220, 140, 255]，下半（保留）涂暖浅蓝 [180, 200, 240, 255]
        let cut_color = [120u8, 220, 140, 255];
        let keep_color = [180u8, 200, 240, 255];
        for y in 0..h {
            let color = if y < 80 { cut_color } else { keep_color };
            for x in 0..w {
                let o = ((y * w + x) * 4) as usize;
                rgba[o..o + 4].copy_from_slice(&color);
            }
        }
        let band = CropBand {
            width: w,
            height: h,
            rgba,
            cut_offset: 80,
            total_extent: 4800,
            cut_px: 84,
            net_extent: 4716,
            horizontal: false,
            is_start_edge: true,
        };
        let (pm, layout) =
            render_crop_loupe(&band, RenderOpts::default(), ui_100(), &crate::theme::LIGHT).expect("渲染成功");
        let cx = layout.well_x + layout.well_w as i32 / 2;
        let line_y = cut_line_coord(&layout, false, true);
        assert_eq!(line_y, layout.well_y + 79);

        // 裁切线自身为精确 1px 暖陶土色
        assert_eq!(px_at(&pm, cx, line_y), crate::theme::LIGHT.accent);
        // 保留侧从紧邻裁切线下方第 1 行起全部保持 100% 原始像素
        assert_eq!(px_at(&pm, cx, line_y + 1), keep_color);
        assert_eq!(px_at(&pm, cx, layout.well_y + 120), keep_color);
        // 被裁除一侧叠加暖深色遮罩，明显暗于原色
        let dimmed = px_at(&pm, cx, layout.well_y + 20);
        assert_eq!(dimmed, apply_cut_veil(cut_color));
        assert!(dimmed[1] < cut_color[1] / 2 + 40);

        // 底部裁剪验证对称行为：上方保留 100% 原色，下方压暗，裁切线贴在下方首行
        let bot_band = CropBand {
            is_start_edge: false,
            ..band
        };
        let (pm_b, layout_b) = render_crop_loupe(
            &bot_band,
            RenderOpts {
                shift_fine: true,
                ..Default::default()
            },
            ui_100(),
            &crate::theme::DARK,
        )
        .expect("底裁深色渲染成功");
        let bot_line = cut_line_coord(&layout_b, false, false);
        assert_eq!(bot_line, layout_b.well_y + 80);
        assert_eq!(px_at(&pm_b, cx, bot_line), crate::theme::DARK.accent);
        assert_eq!(
            px_at(&pm_b, cx, bot_line - 1),
            cut_color,
            "底裁保留侧紧邻行应 100% 原始像素"
        );
        assert_eq!(px_at(&pm_b, cx, bot_line + 1), apply_cut_veil(keep_color));
    }

    #[test]
    fn render_crop_loupe_pans_wide_1200px_image_by_focus_frac() {
        let (w, h) = (1200u32, 160u32);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        // 按列编码唯一颜色，便于断言精确的 1:1 水平平移起点
        for y in 0..h {
            for x in 0..w {
                let o = ((y * w + x) * 4) as usize;
                rgba[o] = (x & 0xff) as u8;
                rgba[o + 1] = ((x >> 8) & 0xff) as u8;
                rgba[o + 2] = 190;
                rgba[o + 3] = 255;
            }
        }
        let band = CropBand {
            width: w,
            height: h,
            rgba,
            cut_offset: 80,
            total_extent: 6000,
            cut_px: 120,
            net_extent: 5880,
            horizontal: false,
            is_start_edge: true,
        };
        let decode_col = |pm: &Pixmap, layout: &LoupeLayout| -> u32 {
            // 取保留侧内部像素（避开左右 4px 三角标）
            let p = px_at(pm, layout.well_x + 20, layout.well_y + 100);
            u32::from(p[0]) | (u32::from(p[1]) << 8)
        };
        let (pm_left, l_left) = render_crop_loupe(
            &band,
            RenderOpts {
                focus_frac: 0.0,
                ..Default::default()
            },
            ui_100(),
            &crate::theme::LIGHT,
        )
        .unwrap();
        let (pm_mid, l_mid) = render_crop_loupe(
            &band,
            RenderOpts {
                focus_frac: 0.5,
                ..Default::default()
            },
            ui_100(),
            &crate::theme::LIGHT,
        )
        .unwrap();
        let (pm_right, l_right) = render_crop_loupe(
            &band,
            RenderOpts {
                focus_frac: 1.0,
                ..Default::default()
            },
            ui_100(),
            &crate::theme::LIGHT,
        )
        .unwrap();

        let max_scroll = w - l_left.well_w;
        assert_eq!(decode_col(&pm_left, &l_left), 20);
        assert_eq!(decode_col(&pm_mid, &l_mid), max_scroll / 2 + 20);
        assert_eq!(decode_col(&pm_right, &l_right), max_scroll + 20);
    }

    #[test]
    fn render_crop_loupe_horizontal_preserves_kept_and_pans_vertically() {
        let (w, h) = (168u32, 720u32);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let o = ((y * w + x) * 4) as usize;
                rgba[o] = (y & 0xff) as u8;
                rgba[o + 1] = ((y >> 8) & 0xff) as u8;
                rgba[o + 2] = if x < 84 { 90 } else { 210 };
                rgba[o + 3] = 255;
            }
        }
        let band = CropBand {
            width: w,
            height: h,
            rgba,
            cut_offset: 84,
            total_extent: 4200,
            cut_px: 140,
            net_extent: 4060,
            horizontal: true,
            is_start_edge: true,
        };
        let (pm_top, layout) = render_crop_loupe(
            &band,
            RenderOpts {
                focus_frac: 0.0,
                shift_fine: true,
                ..Default::default()
            },
            ui_100(),
            &crate::theme::LIGHT,
        )
        .unwrap();
        let line_x = cut_line_coord(&layout, true, true);
        let cy = layout.well_y + 40;
        assert_eq!(px_at(&pm_top, line_x, cy), crate::theme::LIGHT.accent);
        // 保留侧（右侧）紧邻列保持原像素，且行号精确等于 40
        let kept_top = px_at(&pm_top, line_x + 1, cy);
        assert_eq!(kept_top, [40, 0, 210, 255]);
        // 裁除侧（左侧）被压暗
        assert_eq!(px_at(&pm_top, line_x - 2, cy), apply_cut_veil([40, 0, 90, 255]));

        // focus_frac = 1.0 垂直平移到底部
        let (pm_bot, l_bot) = render_crop_loupe(
            &band,
            RenderOpts {
                focus_frac: 1.0,
                shift_fine: false,
                ..Default::default()
            },
            ui_100(),
            &crate::theme::LIGHT,
        )
        .unwrap();
        let max_scroll = h - l_bot.well_h;
        let kept_bot = px_at(&pm_bot, line_x + 1, l_bot.well_y + 40);
        let row_id = u32::from(kept_bot[0]) | (u32::from(kept_bot[1]) << 8);
        assert_eq!(row_id, max_scroll + 40);
    }

    #[test]
    fn compute_loupe_rect_anchors_inner_side_and_clamps_to_screen() {
        let screen = SelRect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1080,
        };
        let ui = ui_100();
        let gap = ui.px(GAP_BASE);

        // 预览窗在屏幕右侧 -> 放大镜紧贴其左侧
        let prev_right = SelRect {
            x: 1640,
            y: 200,
            w: 240,
            h: 560,
        };
        let r = compute_loupe_rect(prev_right, (1760, 340), 456, 196, screen, ui);
        assert_eq!(r.x + r.w + gap, prev_right.x, "预览靠右时放大镜应在左侧并留 10px 间距");
        assert_eq!(r.y + r.h / 2, 340, "垂直方向应对齐裁切缝");

        // 预览窗在屏幕左侧 -> 放大镜紧贴其右侧
        let prev_left = SelRect {
            x: 20,
            y: 200,
            w: 240,
            h: 560,
        };
        let r = compute_loupe_rect(prev_left, (140, 340), 456, 196, screen, ui);
        assert_eq!(
            r.x,
            prev_left.x + prev_left.w + gap,
            "预览靠左时放大镜应在右侧并留 10px 间距"
        );

        // 裁切缝贴近屏顶 / 屏底时严格钳位回屏幕内
        let top_clamped = compute_loupe_rect(prev_right, (1760, 12), 456, 196, screen, ui);
        assert_eq!(top_clamped.y, gap);
        let bot_clamped = compute_loupe_rect(prev_right, (1760, 1075), 456, 196, screen, ui);
        assert_eq!(bot_clamped.y + bot_clamped.h, screen.h - gap);

        // 超窄屏幕水平钳位不越界
        let tiny = SelRect {
            x: 0,
            y: 0,
            w: 600,
            h: 400,
        };
        let clamped = compute_loupe_rect(
            SelRect {
                x: 420,
                y: 20,
                w: 170,
                h: 360,
            },
            (500, 200),
            456,
            196,
            tiny,
            ui,
        );
        assert!(clamped.x >= tiny.x && clamped.x + clamped.w <= tiny.x + tiny.w);
    }

    /// 构造拟真的长截图文章/代码卡片局部画面，用于 Light / Dark 视觉走查。
    fn synth_editorial_strip(w: u32, h: u32, dark: bool) -> Vec<u8> {
        let mut pm = Pixmap::new(w, h).unwrap();
        let (page_bg, card_bg, border, ink, dim, bar_bg, code_bg) = if dark {
            (
                [24u8, 24, 23, 255],
                [35, 35, 33, 255],
                [66, 65, 61, 255],
                [246, 244, 238, 255],
                [172, 170, 162, 255],
                [46, 45, 42, 255],
                [42, 41, 38, 255],
            )
        } else {
            (
                [246u8, 244, 238, 255],
                [255, 255, 253, 255],
                [219, 215, 205, 255],
                [24, 24, 22, 255],
                [108, 106, 100, 255],
                [238, 235, 226, 255],
                [242, 239, 231, 255],
            )
        };
        pm.fill(tiny_skia::Color::from_rgba8(page_bg[0], page_bg[1], page_bg[2], 255));

        // 顶部粘滞导航条（模拟想被裁掉的 0..76px 页眉区）
        if let Some(r) = Rect::from_xywh(0.0, 0.0, w as f32, 74.0) {
            pm.fill_rect(r, &paint_of(bar_bg), Transform::identity(), None);
        }
        if let Some(r) = Rect::from_xywh(0.0, 74.0, w as f32, 1.0) {
            pm.fill_rect(r, &paint_of(border), Transform::identity(), None);
        }
        let nav_spec = dwrite::FontSpec::ui_medium(13.0);
        let small_spec = dwrite::FontSpec::ui(12.0);
        let mono_spec = dwrite::FontSpec::mono(12.0);
        dwrite::draw(
            &mut pm,
            Point::new(28.0, 24.0),
            "Loupe 文档 · 长截图与像素级裁剪",
            &nav_spec,
            ink,
            Transform::identity(),
        );
        dwrite::draw(
            &mut pm,
            Point::new(410.0, 26.0),
            "首页   指南   快捷键   发行说明   v0.20.1",
            &small_spec,
            dim,
            Transform::identity(),
        );
        dwrite::draw(
            &mut pm,
            Point::new(28.0, 50.0),
            "导航栏辅助条（向下拖动顶裁线即可精准切齐正卡片上沿）",
            &small_spec,
            dim,
            Transform::identity(),
        );

        // 下半正文卡片（80..156px，紧贴裁切线下方保持 1:1 清晰文字与代码行）
        rounded_rect(
            &mut pm,
            SelRect {
                x: 24,
                y: 80,
                w: w as i32 - 48,
                h: h as i32 - 84,
            },
            8.0,
            card_bg,
            Some(border),
        );
        let h_spec = dwrite::FontSpec::ui_medium(15.0);
        dwrite::draw(
            &mut pm,
            Point::new(42.0, 90.0),
            "1:1 全分辨率裁切放大镜：按住 Shift 逐像素对齐边缘",
            &h_spec,
            ink,
            Transform::identity(),
        );
        dwrite::draw(
            &mut pm,
            Point::new(42.0, 114.0),
            "在窄缩略图上拖动裁切线时，可左右滑动鼠标实时巡检宽图任意一列原像素。",
            &small_spec,
            dim,
            Transform::identity(),
        );
        rounded_rect(
            &mut pm,
            SelRect {
                x: 42,
                y: 134,
                w: 560,
                h: 20,
            },
            4.0,
            code_bg,
            Some(border),
        );
        dwrite::draw(
            &mut pm,
            Point::new(50.0, 136.0),
            "cargo test -- longshot::   // 1:1 native pixel crop band O(band)",
            &mono_spec,
            ink,
            Transform::identity(),
        );

        // 右侧附加信息卡（测试宽图平移到右侧也能看到清晰内容）
        rounded_rect(
            &mut pm,
            SelRect {
                x: 636,
                y: 88,
                w: 276,
                h: 64,
            },
            6.0,
            code_bg,
            Some(border),
        );
        dwrite::draw(
            &mut pm,
            Point::new(650.0, 96.0),
            "净高 4820 px · 原图 1:1 采样",
            &nav_spec,
            ink,
            Transform::identity(),
        );
        dwrite::draw(
            &mut pm,
            Point::new(650.0, 120.0),
            "Shift 拖动：每移动 1px 裁切 1px",
            &small_spec,
            dim,
            Transform::identity(),
        );
        pm.data().to_vec()
    }

    /// 构造底裁视觉走查条带：上半为保留正文与代码块，下半为待裁除的粘滞底栏。
    fn synth_bottom_strip(w: u32, h: u32, dark: bool) -> Vec<u8> {
        let mut pm = Pixmap::new(w, h).unwrap();
        let (page_bg, card_bg, border, ink, dim, bar_bg, code_bg) = if dark {
            (
                [24u8, 24, 23, 255],
                [35, 35, 33, 255],
                [66, 65, 61, 255],
                [246, 244, 238, 255],
                [172, 170, 162, 255],
                [46, 45, 42, 255],
                [42, 41, 38, 255],
            )
        } else {
            (
                [246u8, 244, 238, 255],
                [255, 255, 253, 255],
                [219, 215, 205, 255],
                [24, 24, 22, 255],
                [108, 106, 100, 255],
                [238, 235, 226, 255],
                [242, 239, 231, 255],
            )
        };
        pm.fill(tiny_skia::Color::from_rgba8(page_bg[0], page_bg[1], page_bg[2], 255));

        let nav_spec = dwrite::FontSpec::ui_medium(13.0);
        let small_spec = dwrite::FontSpec::ui(12.0);
        let mono_spec = dwrite::FontSpec::mono(12.0);
        // 上半保留正文卡片（4..78px，紧贴底裁线上方）
        rounded_rect(
            &mut pm,
            SelRect {
                x: 24,
                y: 4,
                w: w as i32 - 48,
                h: 74,
            },
            8.0,
            card_bg,
            Some(border),
        );
        dwrite::draw(
            &mut pm,
            Point::new(42.0, 14.0),
            "正文末尾段落：底裁线贴齐卡片下缘，完整保留圆角描边",
            &nav_spec,
            ink,
            Transform::identity(),
        );
        rounded_rect(
            &mut pm,
            SelRect {
                x: 42,
                y: 42,
                w: 480,
                h: 22,
            },
            4.0,
            code_bg,
            Some(border),
        );
        dwrite::draw(
            &mut pm,
            Point::new(50.0, 45.0),
            "Shift + Drag -> 1:1 native pixel precision (0px jump)",
            &mono_spec,
            ink,
            Transform::identity(),
        );
        // 右侧数据摘要卡（被 focus_frac=0.78 聚焦到视野中央）
        rounded_rect(
            &mut pm,
            SelRect {
                x: 560,
                y: 12,
                w: 356,
                h: 56,
            },
            6.0,
            code_bg,
            Some(border),
        );
        dwrite::draw(
            &mut pm,
            Point::new(576.0, 20.0),
            "导出净高 4820 px · 裁除底部浮栏 56 px",
            &nav_spec,
            ink,
            Transform::identity(),
        );
        dwrite::draw(
            &mut pm,
            Point::new(576.0, 42.0),
            "按住 Shift 精调时，鼠标每移 1px 裁切线动 1px",
            &small_spec,
            dim,
            Transform::identity(),
        );

        // 下半粘滞底栏（84..160px，位于底裁线下方将被裁除）
        if let Some(r) = Rect::from_xywh(0.0, 84.0, w as f32, (h - 84) as f32) {
            pm.fill_rect(r, &paint_of(bar_bg), Transform::identity(), None);
        }
        if let Some(r) = Rect::from_xywh(0.0, 84.0, w as f32, 1.0) {
            pm.fill_rect(r, &paint_of(border), Transform::identity(), None);
        }
        dwrite::draw(
            &mut pm,
            Point::new(42.0, 102.0),
            "页面底部版权与 Cookie 通知条（位于裁切线下方，导出时裁除）",
            &small_spec,
            dim,
            Transform::identity(),
        );
        dwrite::draw(
            &mut pm,
            Point::new(560.0, 102.0),
            "快速评论输入框 · 分享 · 回到顶部   [待裁除区域]",
            &small_spec,
            dim,
            Transform::identity(),
        );
        pm.data().to_vec()
    }

    /// 视觉走查导出：`cargo test crop_loupe_visual_dump -- --ignored --nocapture`
    /// 输出 `%TEMP%\loupe-visual-qa\crop_loupe_light.png` 与 `crop_loupe_dark.png`。
    #[test]
    #[ignore]
    fn crop_loupe_visual_dump() {
        let out_dir = std::env::temp_dir().join("loupe-visual-qa");
        std::fs::create_dir_all(&out_dir).expect("创建视觉 QA 目录");
        let ui = ui_100();

        for (name, dark, palette) in [
            ("light", false, &crate::theme::LIGHT),
            ("dark", true, &crate::theme::DARK),
        ] {
            let strip_w = 960u32;
            let strip_h = 160u32;
            let top_rgba = synth_editorial_strip(strip_w, strip_h, dark);
            let bot_rgba = synth_bottom_strip(strip_w, strip_h, dark);

            let top_band = CropBand {
                width: strip_w,
                height: strip_h,
                rgba: top_rgba,
                cut_offset: 80,
                total_extent: 4960,
                cut_px: 84,
                net_extent: 4820,
                horizontal: false,
                is_start_edge: true,
            };
            let bot_band = CropBand {
                width: strip_w,
                height: strip_h,
                rgba: bot_rgba,
                cut_offset: 80,
                total_extent: 4960,
                cut_px: 56,
                net_extent: 4820,
                horizontal: false,
                is_start_edge: false,
            };

            let (pm_top, l_top) = render_crop_loupe(
                &top_band,
                RenderOpts {
                    focus_frac: 0.04,
                    shift_fine: false,
                    ..Default::default()
                },
                ui,
                palette,
            )
            .expect("顶裁卡片");
            let (pm_bot, l_bot) = render_crop_loupe(
                &bot_band,
                RenderOpts {
                    focus_frac: 0.78,
                    shift_fine: true,
                    ..Default::default()
                },
                ui,
                palette,
            )
            .expect("底裁精调卡片");

            let pad = 24u32;
            let gap = 24u32;
            let canvas_w = pad * 2 + l_top.card_w + gap + l_bot.card_w;
            let canvas_h = pad * 2 + l_top.card_h.max(l_bot.card_h);
            let mut sheet = Pixmap::new(canvas_w, canvas_h).unwrap();
            let sheet_bg = if dark {
                tiny_skia::Color::from_rgba8(18, 18, 17, 255)
            } else {
                tiny_skia::Color::from_rgba8(232, 229, 221, 255)
            };
            sheet.fill(sheet_bg);
            sheet.draw_pixmap(
                pad as i32,
                pad as i32,
                pm_top.as_ref(),
                &tiny_skia::PixmapPaint::default(),
                Transform::identity(),
                None,
            );
            sheet.draw_pixmap(
                (pad + l_top.card_w + gap) as i32,
                pad as i32,
                pm_bot.as_ref(),
                &tiny_skia::PixmapPaint::default(),
                Transform::identity(),
                None,
            );

            let path = out_dir.join(format!("crop_loupe_{name}.png"));
            std::fs::write(&path, sheet.encode_png().expect("编码 PNG")).expect("写入 PNG");
            eprintln!("已输出 {path:?} ({canvas_w}x{canvas_h})");
        }
    }
}
