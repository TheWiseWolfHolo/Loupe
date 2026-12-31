// SPDX-License-Identifier: GPL-3.0-only
//! 贴图边缘/四角等比缩放与右键拖拽 ROI 局部裁切：
//! - 边缘 6px 命中检测与对应方向光标映射（`ResizeEdge`），支持等比拖拽缩放并固定对角锚点；
//! - 右键拖拽超过 6px 绘制暖陶土 ROI 框并换算到 `raw` 像素坐标；
//! - 折叠态自动按 ROI 切片生成缩略图，右键菜单支持「裁剪为选中区域」并静默重跑 OCR。

use tiny_skia::{IntSize, PathBuilder, Pixmap, Rect, Stroke, StrokeDash, Transform};
use windows::Win32::Foundation::RECT;
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, KillTimer, LoadCursorW, SWP_NOACTIVATE,
    SWP_SHOWWINDOW, SetCursor, SetWindowPos,
};
use windows::core::PCWSTR;

use crate::overlay::shape::paint_of;
use crate::theme::ACCENT_RGB;

use super::border;
use super::fx::ColorFx;
use super::scale;
use super::window::PinWindow;
use super::zoom::{MAX_SIDE, SCALE_MAX, SCALE_MIN, TIMER_FINAL};

/// 边缘/四角缩放命中宽度（物理像素）。
pub(super) const EDGE_HIT_PX: i32 = 6;
/// 右键移动超过此阈值进入 ROI 框选（否则松开弹右键菜单）。
pub(super) const ROI_DRAG_THRESHOLD: i32 = 6;

/// 边缘或四角命中区域。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum ResizeEdge {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    Left,
    Right,
    Top,
    Bottom,
}

impl ResizeEdge {
    pub(super) fn cursor_id(self) -> PCWSTR {
        match self {
            Self::TopLeft | Self::BottomRight => IDC_SIZENWSE,
            Self::TopRight | Self::BottomLeft => IDC_SIZENESW,
            Self::Left | Self::Right => IDC_SIZEWE,
            Self::Top | Self::Bottom => IDC_SIZENS,
        }
    }
}

/// 边缘拖拽缩放会话状态。
#[derive(Clone, Copy, Debug)]
pub(super) struct ResizeDrag {
    pub(super) edge: ResizeEdge,
    pub(super) start_cursor: (i32, i32),
    pub(super) start_rect: RECT,
}

/// 命中检测：判断客户区坐标 `(x, y)` 是否落在宽 `w` 高 `h`（含边框偏移 `content_off`）贴图的边缘或四角缩放区。
pub(super) fn hit_resize_edge(x: i32, y: i32, w: i32, h: i32, content_off: i32) -> Option<ResizeEdge> {
    if w < 24 || h < 24 || x < 0 || y < 0 || x >= w || y >= h {
        return None;
    }
    // 兼顾有/无阴影边框：内容边界外扩与内缩均覆盖 6px，且最多占窗口 1/4 避免小贴图无法拖动
    let mx = (content_off + EDGE_HIT_PX).min(w / 4).max(EDGE_HIT_PX.min(w / 3));
    let my = (content_off + EDGE_HIT_PX).min(h / 4).max(EDGE_HIT_PX.min(h / 3));
    let left = x < mx;
    let right = x >= w - mx;
    let top = y < my;
    let bottom = y >= h - my;

    match (left, right, top, bottom) {
        (true, _, true, _) => Some(ResizeEdge::TopLeft),
        (_, true, true, _) => Some(ResizeEdge::TopRight),
        (true, _, _, true) => Some(ResizeEdge::BottomLeft),
        (_, true, _, true) => Some(ResizeEdge::BottomRight),
        (true, _, _, _) => Some(ResizeEdge::Left),
        (_, true, _, _) => Some(ResizeEdge::Right),
        (_, _, true, _) => Some(ResizeEdge::Top),
        (_, _, _, true) => Some(ResizeEdge::Bottom),
        _ => None,
    }
}

/// 计算等比拖拽缩放后的目标窗口矩形 `(left, top, width, height)`（固定对边或对角锚点不动）。
pub(super) fn compute_edge_resize(
    edge: ResizeEdge,
    start_rect: (i32, i32, i32, i32), // (left, top, right, bottom)
    dx: i32,
    dy: i32,
    orig_w: u32,
    orig_h: u32,
) -> (i32, i32, u32, u32) {
    let (sl, st, sr, sb) = start_rect;
    let sw = (sr - sl).max(1) as f32;
    let sh = (sb - st).max(1) as f32;
    let ow = orig_w.max(1) as f32;
    let oh = orig_h.max(1) as f32;

    let target_scale = match edge {
        ResizeEdge::Right => (sw + dx as f32) / ow,
        ResizeEdge::Left => (sw - dx as f32) / ow,
        ResizeEdge::Bottom => (sh + dy as f32) / oh,
        ResizeEdge::Top => (sh - dy as f32) / oh,
        ResizeEdge::BottomRight => {
            let sx = (sw + dx as f32) / ow;
            let sy = (sh + dy as f32) / oh;
            let cur = sw / ow;
            if (sx - cur).abs() >= (sy - cur).abs() { sx } else { sy }
        }
        ResizeEdge::BottomLeft => {
            let sx = (sw - dx as f32) / ow;
            let sy = (sh + dy as f32) / oh;
            let cur = sw / ow;
            if (sx - cur).abs() >= (sy - cur).abs() { sx } else { sy }
        }
        ResizeEdge::TopRight => {
            let sx = (sw + dx as f32) / ow;
            let sy = (sh - dy as f32) / oh;
            let cur = sw / ow;
            if (sx - cur).abs() >= (sy - cur).abs() { sx } else { sy }
        }
        ResizeEdge::TopLeft => {
            let sx = (sw - dx as f32) / ow;
            let sy = (sh - dy as f32) / oh;
            let cur = sw / ow;
            if (sx - cur).abs() >= (sy - cur).abs() { sx } else { sy }
        }
    }
    .clamp(SCALE_MIN, SCALE_MAX);

    let nw = ((ow * target_scale).round() as u32).clamp(16, MAX_SIDE);
    let nh = ((oh * target_scale).round() as u32).clamp(16, MAX_SIDE);
    let nwi = nw as i32;
    let nhi = nh as i32;

    let nl = match edge {
        ResizeEdge::Left | ResizeEdge::TopLeft | ResizeEdge::BottomLeft => sr - nwi,
        ResizeEdge::Right | ResizeEdge::TopRight | ResizeEdge::BottomRight => sl,
        ResizeEdge::Top | ResizeEdge::Bottom => (sl + sr) / 2 - nwi / 2,
    };
    let nt = match edge {
        ResizeEdge::Top | ResizeEdge::TopLeft | ResizeEdge::TopRight => sb - nhi,
        ResizeEdge::Bottom | ResizeEdge::BottomLeft | ResizeEdge::BottomRight => st,
        ResizeEdge::Left | ResizeEdge::Right => (st + sb) / 2 - nhi / 2,
    };
    (nl, nt, nw, nh)
}

/// 将客户区拖拽两点转换为 `raw` 像素坐标下的 ROI `(x, y, w, h)`（过小时返回 `None`）。
pub(super) fn client_points_to_raw_roi(
    a: (i32, i32),
    b: (i32, i32),
    pad: u32,
    scale_factor: f32,
    raw_w: u32,
    raw_h: u32,
) -> Option<(u32, u32, u32, u32)> {
    if raw_w == 0 || raw_h == 0 || scale_factor <= 0.0 {
        return None;
    }
    let off = pad as f32 * scale_factor;
    let to_raw_x = |cx: i32| ((cx as f32 - off) / scale_factor).round().clamp(0.0, raw_w as f32) as u32;
    let to_raw_y = |cy: i32| ((cy as f32 - off) / scale_factor).round().clamp(0.0, raw_h as f32) as u32;
    let x0 = to_raw_x(a.0.min(b.0));
    let x1 = to_raw_x(a.0.max(b.0));
    let y0 = to_raw_y(a.1.min(b.1));
    let y1 = to_raw_y(a.1.max(b.1));
    let rw = x1.saturating_sub(x0);
    let rh = y1.saturating_sub(y0);
    if rw < 4 || rh < 4 {
        return None;
    }
    Some((x0, y0, rw, rh))
}

/// 从 `Pixmap` 精确裁出 `(x, y, w, h)` 子图。
pub(super) fn crop_pixmap_rect(src: &Pixmap, (x, y, w, h): (u32, u32, u32, u32)) -> Option<Pixmap> {
    let sw = src.width();
    let sh = src.height();
    let x0 = x.min(sw);
    let y0 = y.min(sh);
    let x1 = x.saturating_add(w).min(sw);
    let y1 = y.saturating_add(h).min(sh);
    let cw = x1.saturating_sub(x0);
    let ch = y1.saturating_sub(y0);
    if cw == 0 || ch == 0 {
        return None;
    }
    let mut out = vec![0u8; (cw as usize) * (ch as usize) * 4];
    let sdata = src.data();
    let row_bytes = cw as usize * 4;
    for row in 0..ch as usize {
        let so = ((y0 as usize + row) * sw as usize + x0 as usize) * 4;
        let doff = row * row_bytes;
        out[doff..doff + row_bytes].copy_from_slice(&sdata[so..so + row_bytes]);
    }
    Pixmap::from_vec(out, IntSize::from_wh(cw, ch)?)
}

/// 在上屏帧上叠加绘制暖陶土 ROI 裁切框（拖拽中用半透明暖填充 + 实线，已选定用虚线轮廓）。
pub(super) fn draw_roi_overlay(pm: &mut Pixmap, rect: (f32, f32, f32, f32), dragging: bool) {
    let (x0, y0, x1, y1) = rect;
    let w = (x1 - x0).max(1.0);
    let h = (y1 - y0).max(1.0);
    let Some(r) = Rect::from_xywh(x0, y0, w, h) else {
        return;
    };
    let fill_alpha = if dragging { 38 } else { 20 };
    pm.fill_rect(
        r,
        &paint_of([ACCENT_RGB[0], ACCENT_RGB[1], ACCENT_RGB[2], fill_alpha]),
        Transform::identity(),
        None,
    );

    let mut pb = PathBuilder::new();
    pb.push_rect(r);
    if let Some(path) = pb.finish() {
        let mut stroke = Stroke {
            width: if dragging { 2.0 } else { 1.5 },
            ..Default::default()
        };
        if !dragging {
            stroke.dash = StrokeDash::new(vec![5.0, 3.0], 0.0);
        }
        pm.stroke_path(
            &path,
            &paint_of([ACCENT_RGB[0], ACCENT_RGB[1], ACCENT_RGB[2], 235]),
            &stroke,
            Transform::identity(),
            None,
        );
    }

    // 四角 L 形微型刻度，增强局部裁切可读性
    let tick = 6.0f32.min(w * 0.35).min(h * 0.35);
    if tick >= 2.0 {
        let mut cb = PathBuilder::new();
        // 左上
        cb.move_to(x0, y0 + tick);
        cb.line_to(x0, y0);
        cb.line_to(x0 + tick, y0);
        // 右上
        cb.move_to(x1 - tick, y0);
        cb.line_to(x1, y0);
        cb.line_to(x1, y0 + tick);
        // 左下
        cb.move_to(x0, y1 - tick);
        cb.line_to(x0, y1);
        cb.line_to(x0 + tick, y1);
        // 右下
        cb.move_to(x1 - tick, y1);
        cb.line_to(x1, y1);
        cb.line_to(x1, y1 - tick);
        if let Some(cpath) = cb.finish() {
            let cstroke = Stroke {
                width: 2.5,
                ..Default::default()
            };
            pm.stroke_path(
                &cpath,
                &paint_of([ACCENT_RGB[0], ACCENT_RGB[1], ACCENT_RGB[2], 255]),
                &cstroke,
                Transform::identity(),
                None,
            );
        }
    }
}

impl PinWindow {
    /// 判断客户区点 `(x, y)` 是否命中边缘/四角缩放手柄（锁定或折叠时返回 None）。
    pub(super) fn hit_resize_edge_at(&self, x: i32, y: i32) -> Option<ResizeEdge> {
        if self.locked || self.is_collapsed() {
            return None;
        }
        let off = (self.pad as f32 * self.scale()).round() as i32;
        hit_resize_edge(x, y, self.scaled.width() as i32, self.scaled.height() as i32, off)
    }

    /// 设置边缘缩放方向光标。
    pub(super) fn apply_resize_cursor(&self, edge: ResizeEdge) {
        unsafe {
            if let Ok(h) = LoadCursorW(None, edge.cursor_id()) {
                let _ = SetCursor(Some(h));
            }
        }
    }

    /// 拖拽边缘/四角时执行等比快速预览缩放。
    pub(super) fn update_edge_resize(&mut self, cx: i32, cy: i32) {
        let Some(drag) = self.resizing else {
            return;
        };
        let dx = cx - drag.start_cursor.0;
        let dy = cy - drag.start_cursor.1;
        let sr = (
            drag.start_rect.left,
            drag.start_rect.top,
            drag.start_rect.right,
            drag.start_rect.bottom,
        );
        let (nl, nt, nw, nh) =
            compute_edge_resize(drag.edge, sr, dx, dy, self.original.width(), self.original.height());
        if nw == self.scaled.width() && nh == self.scaled.height() {
            return;
        }
        if self.ocr_active() {
            self.clear_ocr();
        }
        let Some(preview) = scale::resample_nearest(&self.original, nw, nh) else {
            return;
        };
        self.scaled = preview;
        self.preview_dirty = true;
        unsafe {
            let _ = SetWindowPos(
                self.hwnd(),
                Some(self.topmost_hwnd()),
                nl,
                nt,
                nw as i32,
                nh as i32,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
        let _ = self.rebind();
    }

    /// 结束边缘拖拽缩放：精修重采样并恢复静默 OCR。
    pub(super) fn finish_edge_resize(&mut self) {
        self.resizing = None;
        self.finalize_preview();
    }

    /// 计算当前需要叠画的 ROI 矩形（客户区坐标），`None` 表示无需绘制。
    pub(super) fn active_roi_client_rect(&self) -> Option<((f32, f32, f32, f32), bool)> {
        if self.is_collapsed() {
            return None;
        }
        let (cw, ch) = self.content_view_size();
        if self.roi_dragging
            && let Some((sx, sy)) = self.rbtn_down
        {
            let (ex, ey) = self.roi_drag_cur;
            let off = (self.pad as f32 * self.scale()).round();
            let max_x = (cw as f32 - off).max(off);
            let max_y = (ch as f32 - off).max(off);
            let x0 = (sx.min(ex) as f32).clamp(off, max_x);
            let y0 = (sy.min(ey) as f32).clamp(off, max_y);
            let x1 = (sx.max(ex) as f32).clamp(off, max_x);
            let y1 = (sy.max(ey) as f32).clamp(off, max_y);
            return Some(((x0, y0, x1, y1), true));
        }
        if let Some((rx, ry, rw, rh)) = self.roi_crop {
            let s = self.scale();
            let off = self.pad as f32 * s;
            let sy = self.viewport_scroll_y() as f32;
            let x0 = off + rx as f32 * s;
            let y0 = off + ry as f32 * s - sy;
            let x1 = off + (rx + rw) as f32 * s;
            let y1 = off + (ry + rh) as f32 * s - sy;
            return Some(((x0, y0, x1, y1), false));
        }
        None
    }

    /// 清除 ROI 裁切框并重绘。
    pub(super) fn clear_roi_crop(&mut self) {
        if self.roi_crop.take().is_some() {
            let _ = self.rebind();
        }
    }

    /// 去掉两段正文之间的广告、空白或不应分享的内容。另建一张，不破坏带图层的原贴图。
    pub(super) fn remove_band(&mut self, rows: bool) {
        let Some((x, y, rw, rh)) = self.roi_crop else { return };
        let (w, h) = (self.raw.width(), self.raw.height());
        if x.saturating_add(rw) > w || y.saturating_add(rh) > h {
            self.show_toast("区域已变化，请重新框选");
            return;
        }
        let (nw, nh) = if rows { (w, h - rh) } else { (w - rw, h) };
        let Some(mut out) = Pixmap::new(nw, nh) else {
            self.show_toast("至少保留一行或一列");
            return;
        };
        for row in 0..nh {
            let src = if rows && row >= y { row + rh } else { row };
            let start = (src * w) as usize * 4;
            let offset = (row * nw) as usize * 4;
            let n = nw as usize * 4;
            let dest = &mut out.data_mut()[offset..offset + n];
            if rows {
                dest.copy_from_slice(&self.raw.data()[start..start + n]);
            } else {
                let cut = x as usize * 4;
                dest[..cut].copy_from_slice(&self.raw.data()[start..start + cut]);
                let right = start + cut + rw as usize * 4;
                dest[cut..].copy_from_slice(&self.raw.data()[right..right + n - cut]);
            }
        }
        crate::overlay::irregular::unpremultiply_in_place(&mut out);
        match super::create_document(
            out,
            Vec::new(),
            self.hinstance,
            crate::settings::PinPosition::Center,
            None,
            self.show_border,
            super::Recognition::Quiet,
            self.private,
        ) {
            Ok(_) => self.clear_roi_crop(),
            Err(e) => self.show_toast(e),
        }
    }

    /// 将当前 `roi_crop` 提交为贴图真实裁剪内容（更新底图与显示帧，清除裁切框并静默重跑 OCR）。
    pub(super) fn commit_roi_crop(&mut self) {
        let Some(roi @ (rx, ry, _, _)) = self.roi_crop else {
            return;
        };
        if self.is_collapsed() {
            self.toggle_collapse();
        }
        self.finalize_preview();
        let Some(cropped_raw) = crop_pixmap_rect(&self.raw, roi) else {
            return;
        };
        // ROI 属于当前图像方向。保留可平移的对象，旋转或应用滤镜后则以可见像素为准。
        let keep_layers = self.geo_ops.is_empty()
            && self.fx.is_identity()
            && !self.hide_annotations
            && self.annotations.iter().all(|o| {
                let b = o.bounds();
                b.x0 >= rx as f32
                    && b.y0 >= ry as f32
                    && b.x1 <= (rx + cropped_raw.width()) as f32
                    && b.y1 <= (ry + cropped_raw.height()) as f32
            });
        let cropped_clean = if keep_layers {
            let Some(pm) = crop_pixmap_rect(&self.clean_raw, roi) else {
                return;
            };
            pm
        } else {
            cropped_raw.clone()
        };
        let Some((framed, next_pad)) = border::frame_for_pin(
            &cropped_raw,
            self.show_border,
            border::min_interactive_frame_px(),
            super::theme_palette(),
        ) else {
            return;
        };
        let cur_scale = self.scale();
        let rect = unsafe {
            let mut r = RECT::default();
            let _ = GetWindowRect(self.hwnd(), &mut r);
            r
        };

        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_FINAL);
        }
        self.stop_anim();
        self.preview_dirty = false;
        self.roi_crop = None;
        self.pad = next_pad;
        if self.ocr_active() {
            self.clear_ocr();
        }
        self.clean_raw = cropped_clean;
        self.source = None;
        self.text = None;
        self.zoom_request = None;
        if keep_layers {
            for obj in &mut self.annotations {
                obj.kind.translate(-(rx as f32), -(ry as f32));
            }
        } else {
            self.annotations.clear();
            self.hide_annotations = false;
        }
        self.geo_ops.clear();
        self.base_raw = cropped_raw.clone();
        self.geo_raw = cropped_raw.clone();
        self.fx = ColorFx::default();
        let prev_scroll_y = self.viewport_scroll_y();
        self.raw = cropped_raw;
        self.original = framed;

        let Some((win_w, vh)) = self.resync_viewport_for_new_original(cur_scale) else {
            return;
        };
        let raw_nx = rect.left + (rx as f32 * cur_scale).round() as i32;
        let raw_ny = rect.top + (ry as f32 * cur_scale).round() as i32 - prev_scroll_y;
        let (nx, ny) = Self::clamp_pos_to_work_area(raw_nx, raw_ny, win_w as i32, vh as i32, rect.left, rect.top);
        self.move_to.set(Some((nx, ny)));
        unsafe {
            let _ = SetWindowPos(
                self.hwnd(),
                Some(self.topmost_hwnd()),
                nx,
                ny,
                win_w as i32,
                vh as i32,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
        let _ = self.rebind();
        self.start_quiet_ocr();
        self.show_toast("已裁剪为选中区域");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_hit_detects_all_corners_edges_and_center() {
        let (w, h, off) = (200, 140, 8);
        assert_eq!(hit_resize_edge(2, 2, w, h, off), Some(ResizeEdge::TopLeft));
        assert_eq!(hit_resize_edge(195, 3, w, h, off), Some(ResizeEdge::TopRight));
        assert_eq!(hit_resize_edge(4, 136, w, h, off), Some(ResizeEdge::BottomLeft));
        assert_eq!(hit_resize_edge(196, 136, w, h, off), Some(ResizeEdge::BottomRight));
        assert_eq!(hit_resize_edge(3, 70, w, h, off), Some(ResizeEdge::Left));
        assert_eq!(hit_resize_edge(196, 70, w, h, off), Some(ResizeEdge::Right));
        assert_eq!(hit_resize_edge(100, 4, w, h, off), Some(ResizeEdge::Top));
        assert_eq!(hit_resize_edge(100, 135, w, h, off), Some(ResizeEdge::Bottom));
        assert_eq!(hit_resize_edge(100, 70, w, h, off), None);
    }

    #[test]
    fn edge_resize_preserves_aspect_and_anchors_opposite_side() {
        let start = (100, 50, 300, 150); // 200x100
        // 向右拉宽 100px -> 300x150，左缘保持 100
        let (l, t, w, h) = compute_edge_resize(ResizeEdge::Right, start, 100, 0, 200, 100);
        assert_eq!((w, h), (300, 150));
        assert_eq!(l, 100);
        assert_eq!(t, 25); // 垂直中心保持 100

        // 向左拉宽 100px -> 右缘保持 300，左缘变为 0
        let (l2, _, w2, h2) = compute_edge_resize(ResizeEdge::Left, start, -100, 0, 200, 100);
        assert_eq!((w2, h2), (300, 150));
        assert_eq!(l2 + w2 as i32, 300);

        // 左上角向内缩 -> 右下角 (300, 150) 保持不动
        let (l3, t3, w3, h3) = compute_edge_resize(ResizeEdge::TopLeft, start, 100, 50, 200, 100);
        assert_eq!((w3, h3), (100, 50));
        assert_eq!((l3 + w3 as i32, t3 + h3 as i32), (300, 150));
    }

    #[test]
    fn client_roi_mapping_and_crop_roundtrip() {
        let roi = client_points_to_raw_roi((28, 18), (68, 58), 8, 1.0, 100, 80).unwrap();
        assert_eq!(roi, (20, 10, 40, 40));
        // 反向拖拽结果相同
        let roi_rev = client_points_to_raw_roi((68, 58), (28, 18), 8, 1.0, 100, 80).unwrap();
        assert_eq!(roi_rev, roi);
        // 过小框拒绝
        assert!(client_points_to_raw_roi((10, 10), (12, 12), 8, 1.0, 100, 80).is_none());

        let mut pm = Pixmap::new(10, 10).unwrap();
        for y in 0..10u32 {
            for x in 0..10u32 {
                let o = ((y * 10 + x) * 4) as usize;
                pm.data_mut()[o..o + 4].copy_from_slice(&[(x * 20) as u8, (y * 20) as u8, 100, 255]);
            }
        }
        let sub = crop_pixmap_rect(&pm, (2, 3, 4, 5)).unwrap();
        assert_eq!((sub.width(), sub.height()), (4, 5));
        assert_eq!(&sub.data()[0..4], &[40, 60, 100, 255]);
    }
}
