// SPDX-License-Identifier: GPL-3.0-only
//! 像素缓冲与上屏：RGBA↔BGRA 转换、暗化、DIB section、
//! BitBlt 局部上屏、选区裁剪输出。GDI 资源集中创建与释放。

use std::mem::size_of;

use tiny_skia::Pixmap;
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, GetDC, GetMonitorInfoW, HBITMAP, HDC, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

use super::SelRect;
use super::geometry::{expand_rect, intersect_rect, union_rect};

/// 防截屏保护提示胶囊的阴影脏区外扩像素（覆盖 `ShadowStyle::Compact` 左右 3px 与底部 7px 投影）。
pub(super) const PROTECTED_SHADOW_PAD: i32 = 8;
/// 防截屏保护提示胶囊暖琥珀圆点色（`#C97A2B`）。
const PROTECTED_AMBER_DOT: [u8; 4] = [201, 122, 43, 255];
/// 防截屏保护提示胶囊圆点外圈柔和光晕。
const PROTECTED_AMBER_HALO: [u8; 4] = [201, 122, 43, 44];
const PROTECTED_FONT_BASE: f32 = 13.0;
const PROTECTED_PAD_X_BASE: f32 = 14.0;
const PROTECTED_PAD_Y_BASE: f32 = 7.0;
const PROTECTED_MIN_H_BASE: f32 = 32.0;
const PROTECTED_DOT_R_BASE: f32 = 3.5;
const PROTECTED_DOT_GAP_BASE: f32 = 9.0;
const PROTECTED_TOP_MARGIN_BASE: f32 = 18.0;
const PROTECTED_SIDE_MARGIN_BASE: f32 = 12.0;

/// 暗化系数：暗图 = 原图 × `DIM_K` / 256（即叠加一层黑色 alpha=120）。
/// 初始化与「再次截图」共用，避免两边各写一份数值而走形。
pub(super) const DIM_K: u32 = 255 - 120;

/// 当前生效的暗化系数（设置里可调未选区域压暗的程度，默认即 `DIM_K`）。
pub(super) fn dim_k() -> u32 {
    255 - u32::from(crate::settings::tuning::get().shot.dim)
}

impl Drop for super::Overlay {
    /// 释放上屏用 GDI 资源（DIB section 位图 + 内存 DC）与自建 IME 上下文。
    fn drop(&mut self) {
        self.destroy_owned_ime();
        unsafe {
            if !self.mem_dc.0.is_null() {
                let _ = DeleteDC(self.mem_dc);
            }
            if !self.dib_bmp.0.is_null() {
                let _ = DeleteObject(self.dib_bmp.into());
            }
        }
    }
}

impl super::Overlay {
    /// 上屏指定区域：局部 RGBA → BGRA 写入 DIB section，再用 BitBlt 刷到窗口。
    /// 用 BitBlt 而非 SetDIBitsToDevice：后者对 top-down DIB 的源行语义易出错。
    pub(super) fn present_region(&mut self, r: SelRect) {
        let w = self.display.width() as i32;
        let h = self.display.height() as i32;
        let x0 = r.x.clamp(0, w);
        let y0 = r.y.clamp(0, h);
        let x1 = (r.x + r.w).clamp(0, w);
        let y1 = (r.y + r.h).clamp(0, h);
        let rw = x1 - x0;
        let rh = y1 - y0;
        if rw <= 0 || rh <= 0 {
            return;
        }

        // 局部 RGBA → BGRA，直接写入 DIB section（大面积多线程、小面积串行）
        let area = rw as usize * rh as usize;
        let workers = if area >= 1 << 18 {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4)
                .clamp(1, 8)
        } else {
            1
        };
        convert_rgba_to_bgra(self.display.data(), self.dib_bits as usize, w, x0, y0, rw, rh, workers);

        if self.hwnd.0.is_null() {
            return;
        }
        unsafe {
            let hdc = GetDC(Some(self.hwnd));
            if hdc.0.is_null() {
                return;
            }
            let _ = BitBlt(hdc, x0, y0, rw, rh, Some(self.mem_dc), x0, y0, SRCCOPY);
            let _ = ReleaseDC(Some(self.hwnd), hdc);
        }
    }

    /// 当前是否应当绘制防截屏保护提示胶囊（OCR / 文本编辑 / 锁定选区 / 快速保存收尾态下自动让位）。
    pub(super) fn protected_hint_visible(&self) -> bool {
        self.active_protected_hint.is_some()
            && self.active_protected_rect.is_some()
            && !self.locked_selection
            && !self.ocr_active()
            && self.text_edit.is_none()
    }

    /// 窗口显示前按当前光标预计算并预绘防截屏保护提示（避免首帧弹出闪烁）。
    pub(super) fn prime_protected_hint_at_cursor(&mut self) {
        if self.protected_windows.is_empty() || self.locked_selection {
            return;
        }
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_err() {
            return;
        }
        let x = pt.x - self.capture.origin_x;
        let y = pt.y - self.capture.origin_y;
        let (vw, vh) = (self.display.width() as i32, self.display.height() as i32);
        if x < 0 || y < 0 || x >= vw || y >= vh {
            return;
        }
        self.refresh_protected_hint(Some((x, y)), false);
    }

    /// 同步防截屏保护提示状态并在变化时返回最多两块待擦除/重绘脏区（旧胶囊 + 新胶囊，含阴影外扩）。
    pub(super) fn sync_protected_hint_state(&mut self, cursor: Option<(i32, i32)>) -> [Option<SelRect>; 2] {
        if let Some(pt) = cursor {
            self.protected_cursor = Some(pt);
        }
        let blocked = self.locked_selection || self.ocr_active() || self.text_edit.is_some();
        let next_hint = resolve_protected_hint(&self.protected_windows, self.selection, self.protected_cursor, blocked);
        let next_rect = next_hint.as_deref().map(|text| {
            let ref_pt = self
                .protected_cursor
                .or_else(|| self.selection.map(|s| (s.x + s.w / 2, s.y + s.h / 2)))
                .unwrap_or((0, 0));
            let monitor = self.active_cursor_monitor_canvas_rect(ref_pt);
            protected_hint_rect(text, monitor, self.ui)
        });
        if self.active_protected_hint == next_hint && self.active_protected_rect == next_rect {
            return [None, None];
        }
        let old_dirty = self.active_protected_rect.map(|r| expand_rect(r, PROTECTED_SHADOW_PAD));
        let new_dirty = next_rect.map(|r| expand_rect(r, PROTECTED_SHADOW_PAD));
        self.active_protected_hint = next_hint;
        self.active_protected_rect = next_rect;
        [old_dirty, new_dirty]
    }

    /// 同步防截屏保护提示状态并按脏区增量重绘（未变化时零开销；跨屏切换时拆分重绘两块小脏区）。
    pub(super) fn refresh_protected_hint(&mut self, cursor: Option<(i32, i32)>, present: bool) {
        if self.protected_windows.is_empty()
            && self.active_protected_hint.is_none()
            && self.active_protected_rect.is_none()
        {
            if let Some(pt) = cursor {
                self.protected_cursor = Some(pt);
            }
            return;
        }
        let [old_dirty, new_dirty] = self.sync_protected_hint_state(cursor);
        let paint = |this: &mut Self, r: SelRect| {
            if present {
                this.repaint(r);
            } else {
                let _ = this.draw_region(r);
            }
        };
        match (old_dirty, new_dirty) {
            (Some(a), Some(b)) if intersect_rect(a, b).is_some() => {
                if let Some(u) = union_rect(Some(a), Some(b)) {
                    paint(self, u);
                }
            }
            (old, new) => {
                if let Some(a) = old {
                    paint(self, a);
                }
                if let Some(b) = new {
                    paint(self, b);
                }
            }
        }
        if old_dirty.is_some() || new_dirty.is_some() {
            self.refresh_mode_pill(cursor, present);
        }
    }

    /// 取参考点所在显示器在覆盖层画布坐标系中的矩形（同屏缓存，避免鼠标移动重复查询）。
    pub(super) fn active_cursor_monitor_canvas_rect(&mut self, pt: (i32, i32)) -> SelRect {
        let sx = pt.0 + self.capture.origin_x;
        let sy = pt.1 + self.capture.origin_y;
        let cached_hit = self
            .protected_monitor_rect
            .is_some_and(|(l, t, r, b)| sx >= l && sx < r && sy >= t && sy < b);
        if !cached_hit {
            self.protected_monitor_rect = query_monitor_virtual_rect(sx, sy);
        }
        monitor_virtual_to_canvas(
            self.protected_monitor_rect,
            (self.capture.origin_x, self.capture.origin_y),
            (self.display.width() as i32, self.display.height() as i32),
        )
    }
}

/// 查询虚拟屏幕坐标 `(sx, sy)` 所在显示器的物理边界 `(left, top, right, bottom)`。
fn query_monitor_virtual_rect(sx: i32, sy: i32) -> Option<(i32, i32, i32, i32)> {
    unsafe {
        let mon = MonitorFromPoint(POINT { x: sx, y: sy }, MONITOR_DEFAULTTONEAREST);
        if mon.0.is_null() {
            return None;
        }
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(mon, &mut info).as_bool() {
            return None;
        }
        let rc = info.rcMonitor;
        (rc.right > rc.left && rc.bottom > rc.top).then_some((rc.left, rc.top, rc.right, rc.bottom))
    }
}

/// 将显示器虚拟屏幕矩形 `(l, t, r, b)` 投影并裁剪到覆盖层画布坐标系（兼容多屏负坐标）。
fn monitor_virtual_to_canvas(mon: Option<(i32, i32, i32, i32)>, origin: (i32, i32), canvas: (i32, i32)) -> SelRect {
    if let Some((l, t, r, b)) = mon {
        let x0 = (l - origin.0).clamp(0, canvas.0);
        let y0 = (t - origin.1).clamp(0, canvas.1);
        let x1 = (r - origin.0).clamp(0, canvas.0);
        let y1 = (b - origin.1).clamp(0, canvas.1);
        if x1 > x0 && y1 > y0 {
            return SelRect {
                x: x0,
                y: y0,
                w: x1 - x0,
                h: y1 - y0,
            };
        }
    }
    SelRect {
        x: 0,
        y: 0,
        w: canvas.0.max(1),
        h: canvas.1.max(1),
    }
}

/// 根据当前选区 / 光标与保护窗口列表计算应显示的提示文案（纯函数，便于单测）。
fn resolve_protected_hint(
    wins: &[crate::capture::protected::ProtectedWindow],
    selection: Option<SelRect>,
    cursor: Option<(i32, i32)>,
    blocked: bool,
) -> Option<String> {
    if blocked || wins.is_empty() {
        return None;
    }
    let matched = match selection {
        Some(sel) => crate::capture::protected::find_protected_overlapping_rect(
            wins,
            (sel.x, sel.y, sel.x + sel.w, sel.y + sel.h),
        ),
        None => cursor.and_then(|(cx, cy)| crate::capture::protected::find_protected_at_point(wins, cx, cy)),
    };
    matched.map(crate::capture::protected::format_protected_hint)
}

/// 计算防截屏提示胶囊在当前显示器顶部居中的布局矩形（纯函数，便于单测）。
pub(super) fn protected_hint_rect(text: &str, monitor: SelRect, ui: super::ui::Ui) -> SelRect {
    let spec = crate::render::text::FontSpec::ui_medium(ui.f(PROTECTED_FONT_BASE));
    let (tw, th) = crate::render::text::measure(text, &spec);
    let pad_x = ui.f(PROTECTED_PAD_X_BASE);
    let pad_y = ui.f(PROTECTED_PAD_Y_BASE);
    let dot_d = ui.f(PROTECTED_DOT_R_BASE) * 2.0;
    let dot_gap = ui.f(PROTECTED_DOT_GAP_BASE);
    let side_margin = ui.px(PROTECTED_SIDE_MARGIN_BASE);
    let top_margin = ui.px(PROTECTED_TOP_MARGIN_BASE);
    let max_w = (monitor.w - side_margin * 2).max(ui.px(80.0));
    let raw_w = (pad_x * 2.0 + dot_d + dot_gap + tw).ceil() as i32;
    let w = raw_w.min(max_w).max(1);
    let h = ((th + pad_y * 2.0).ceil() as i32).max(ui.px(PROTECTED_MIN_H_BASE));
    let min_x = monitor.x + side_margin;
    let max_x = (monitor.x + monitor.w - w - side_margin).max(min_x);
    let x = (monitor.x + (monitor.w - w) / 2).clamp(min_x, max_x);
    let min_y = monitor.y + side_margin;
    let max_y = (monitor.y + monitor.h - h - side_margin).max(min_y);
    let y = (monitor.y + top_margin).clamp(min_y, max_y);
    SelRect { x, y, w, h }
}

/// 生成防截屏保护提示胶囊的 Claude Editorial 暖琥珀底色与描边色。
fn protected_pill_colors(p: &crate::theme::Palette) -> ([u8; 4], [u8; 4]) {
    let dark = p.bg[0] < 128;
    let t = if dark { 0.62f32 } else { 0.52f32 };
    let mix = |a: u8, b: u8| (a as f32 * (1.0 - t) + b as f32 * t).round() as u8;
    let fill = [
        mix(p.bg[0], p.warning_soft[0]),
        mix(p.bg[1], p.warning_soft[1]),
        mix(p.bg[2], p.warning_soft[2]),
        248,
    ];
    let border = [p.warning_border[0], p.warning_border[1], p.warning_border[2], 235];
    (fill, border)
}

/// 绘制防截屏保护提示胶囊（Claude Editorial 暖琥珀底 + 1px 描边 + `#C97A2B` 圆点 + 锐利正文）。
pub(super) fn draw_protected_hint(
    pixmap: &mut Pixmap,
    rect: SelRect,
    text: &str,
    p: &crate::theme::Palette,
    ui: super::ui::Ui,
) {
    let (fill, border) = protected_pill_colors(p);
    let radius = rect.h as f32 * 0.5;
    crate::theme::chrome::draw_floating_surface(
        pixmap,
        rect,
        radius,
        fill,
        Some(border),
        ui.scale(),
        crate::theme::chrome::ShadowStyle::Compact,
    );

    let pad_x = ui.f(PROTECTED_PAD_X_BASE);
    let dot_r = ui.f(PROTECTED_DOT_R_BASE);
    let cx = rect.x as f32 + pad_x + dot_r;
    let cy = rect.y as f32 + rect.h as f32 * 0.5;

    let mut halo_pb = tiny_skia::PathBuilder::new();
    halo_pb.push_circle(cx, cy, dot_r + ui.f(2.2));
    if let Some(halo_path) = halo_pb.finish() {
        pixmap.fill_path(
            &halo_path,
            &super::shape::paint_of(PROTECTED_AMBER_HALO),
            tiny_skia::FillRule::Winding,
            tiny_skia::Transform::identity(),
            None,
        );
    }
    let mut dot_pb = tiny_skia::PathBuilder::new();
    dot_pb.push_circle(cx, cy, dot_r);
    if let Some(dot_path) = dot_pb.finish() {
        pixmap.fill_path(
            &dot_path,
            &super::shape::paint_of(PROTECTED_AMBER_DOT),
            tiny_skia::FillRule::Winding,
            tiny_skia::Transform::identity(),
            None,
        );
    }

    let spec = crate::render::text::FontSpec::ui_medium(ui.f(PROTECTED_FONT_BASE));
    let (_, th) = crate::render::text::measure(text, &spec);
    let tx = cx + dot_r + ui.f(PROTECTED_DOT_GAP_BASE);
    let ty = rect.y as f32 + (rect.h as f32 - th) * 0.5;
    crate::render::text::draw(
        pixmap,
        crate::editor::Point::new(tx, ty),
        text,
        &spec,
        p.text,
        tiny_skia::Transform::identity(),
    );
}

/// 将 src 的 r 区域拷贝到 dst（原地回贴）。
pub(super) fn blit_region(dst: &mut Pixmap, src: &Pixmap, r: SelRect) {
    let w = dst.width() as i32;
    let h = dst.height() as i32;
    let x0 = r.x.clamp(0, w);
    let y0 = r.y.clamp(0, h);
    let x1 = (r.x + r.w).clamp(0, w);
    let y1 = (r.y + r.h).clamp(0, h);
    let rw = (x1 - x0).max(0);
    let rh = (y1 - y0).max(0);
    for row in 0..rh {
        let off = ((y0 + row) as usize * dst.width() as usize + x0 as usize) * 4;
        dst.data_mut()[off..off + rw as usize * 4].copy_from_slice(&src.data()[off..off + rw as usize * 4]);
    }
}

/// 区域从 src 拷贝到 dst（用于从暗图恢复旧选区区域）。
pub(super) fn restore_region(dst: &mut Pixmap, src: &Pixmap, r: SelRect) {
    blit_region(dst, src, r);
}

/// 区域就地压暗：逐行复用 `dim_chunk`，只碰 r 覆盖的像素。
/// 窗口吸附的候选区先回贴原图再压暗一档，得到「比未选区域亮、比确认后的选区暗」的半亮预览。
pub(super) fn dim_region(dst: &mut Pixmap, r: SelRect, k: u32) {
    let w = dst.width() as i32;
    let h = dst.height() as i32;
    let x0 = r.x.clamp(0, w);
    let y0 = r.y.clamp(0, h);
    let x1 = (r.x + r.w).clamp(0, w);
    let y1 = (r.y + r.h).clamp(0, h);
    let row_bytes = (x1 - x0).max(0) as usize * 4;
    if row_bytes == 0 {
        return;
    }
    for y in y0..y1 {
        let off = (y as usize * w as usize + x0 as usize) * 4;
        dim_chunk(&mut dst.data_mut()[off..off + row_bytes], k);
    }
}

/// 把任意尺寸的 `src`（straight RGBA）盖印到不透明 `dst` 的 (x, y) 处（贴图编辑模式落底图 / 历史帧适配）。
/// 越界部分自动裁切；不透明像素直拷，半透明/全透明像素按 straight alpha 混合到 `dst`，避免透明贴图二次编辑出现纯黑底块。
pub(super) fn stamp(dst: &mut Pixmap, src: &Pixmap, x: i32, y: i32) {
    let (dw, dh) = (dst.width() as i32, dst.height() as i32);
    let (sw, sh) = (src.width() as i32, src.height() as i32);
    let x0 = x.max(0);
    let y0 = y.max(0);
    let x1 = (x + sw).min(dw);
    let y1 = (y + sh).min(dh);
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let cols = (x1 - x0) as usize;
    let sx = (x0 - x) as usize;
    let src_data = src.data();
    let dst_data = dst.data_mut();
    for row in y0..y1 {
        let sy = (row - y) as usize;
        let dst_row = (row as usize * dw as usize + x0 as usize) * 4;
        let src_row = (sy * sw as usize + sx) * 4;
        for c in 0..cols {
            let so = src_row + c * 4;
            let a = u32::from(src_data[so + 3]);
            if a == 0 {
                continue;
            }
            let doff = dst_row + c * 4;
            if a == 255 {
                dst_data[doff..doff + 4].copy_from_slice(&src_data[so..so + 4]);
            } else {
                let inv = 255 - a;
                dst_data[doff] = ((u32::from(src_data[so]) * a + u32::from(dst_data[doff]) * inv + 127) / 255) as u8;
                dst_data[doff + 1] =
                    ((u32::from(src_data[so + 1]) * a + u32::from(dst_data[doff + 1]) * inv + 127) / 255) as u8;
                dst_data[doff + 2] =
                    ((u32::from(src_data[so + 2]) * a + u32::from(dst_data[doff + 2]) * inv + 127) / 255) as u8;
                dst_data[doff + 3] = 255;
            }
        }
    }
}

/// 暗化像素图：逐通道乘以 k/256，多线程分块并行。
pub(super) fn dim_pixmap(pixmap: &mut Pixmap, k: u32) {
    let data = pixmap.data_mut();
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 8);
    if workers == 1 || data.len() < 1 << 20 {
        dim_chunk(data, k);
        return;
    }
    // 每块按 4 字节对齐切分（保证不跨像素）
    let chunk = ((data.len() / workers) + 3) & !3;
    std::thread::scope(|s| {
        for part in data.chunks_mut(chunk) {
            s.spawn(move || dim_chunk(part, k));
        }
    });
}

/// 对一段 RGBA 像素做暗化。
fn dim_chunk(data: &mut [u8], k: u32) {
    for px in data.as_chunks_mut::<4>().0 {
        px[0] = ((px[0] as u32 * k) >> 8) as u8;
        px[1] = ((px[1] as u32 * k) >> 8) as u8;
        px[2] = ((px[2] as u32 * k) >> 8) as u8;
    }
}

/// 创建上屏用 DIB section（BGRA、top-down），返回内存 DC、位图句柄与像素指针。
pub(crate) fn create_dib_surface(w: u32, h: u32) -> Result<(HDC, HBITMAP, *mut u8), String> {
    unsafe {
        let hdc = CreateCompatibleDC(None);
        if hdc.0.is_null() {
            return Err("CreateCompatibleDC 失败".into());
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            bmiColors: [Default::default()],
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let hbmp = match CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(b) => b,
            Err(e) => {
                let _ = DeleteDC(hdc);
                return Err(format!("CreateDIBSection 失败：{e}"));
            }
        };
        let _ = SelectObject(hdc, hbmp.into());
        Ok((hdc, hbmp, bits as *mut u8))
    }
}

/// RGBA → BGRA 写入目标缓冲区：转换 (x0,y0,rw,rh) 区域，按行多线程分块。
/// 目标地址用 usize 传递（裸指针不满足 Send）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn convert_rgba_to_bgra(
    src: &[u8],
    dst_addr: usize,
    w: i32,
    x0: i32,
    y0: i32,
    rw: i32,
    rh: i32,
    workers: usize,
) {
    let stride = w as usize * 4;
    let total_rows = rh as usize;
    let convert_row = move |row: usize| {
        let off = (y0 as usize + row) * stride + x0 as usize * 4;
        unsafe {
            let sp = src.as_ptr().add(off) as *const u32;
            let dp = (dst_addr as *mut u8).add(off) as *mut u32;
            for i in 0..rw as usize {
                let v = *sp.add(i);
                *dp.add(i) = (v & 0xFF00_FF00) | ((v & 0x00FF_0000) >> 16) | ((v & 0x0000_00FF) << 16);
            }
        }
    };

    if workers <= 1 {
        for row in 0..total_rows {
            convert_row(row);
        }
        return;
    }
    let row_chunk = total_rows.div_ceil(workers);
    std::thread::scope(|s| {
        for start in (0..total_rows).step_by(row_chunk.max(1)) {
            let rows = (total_rows - start).min(row_chunk);
            s.spawn(move || {
                for row in start..start + rows {
                    convert_row(row);
                }
            });
        }
    });
}

/// 裁剪出选区像素（水平与垂直边界均安全求交，越界留透明）；尺寸非法时返回 None。
pub(super) fn crop_pixmap(src: &Pixmap, r: SelRect) -> Option<Pixmap> {
    let w = (r.w.max(1)) as u32;
    let h = (r.h.max(1)) as u32;
    let mut out = Pixmap::new(w, h)?;
    let sw = src.width() as i32;
    let sh = src.height() as i32;
    let sx0 = r.x.max(0).min(sw);
    let sx1 = r.x.saturating_add(w as i32).max(0).min(sw);
    if sx1 <= sx0 {
        return Some(out);
    }
    let dx0 = (sx0 - r.x) as usize;
    let copy_bytes = (sx1 - sx0) as usize * 4;
    let src_stride = src.width() as usize * 4;
    let dst_stride = w as usize * 4;
    for (dy, row) in (0..h as i32).enumerate() {
        let sy = r.y + row;
        if sy < 0 || sy >= sh {
            continue;
        }
        let off_src = sy as usize * src_stride + sx0 as usize * 4;
        let off_dst = dy * dst_stride + dx0 * 4;
        out.data_mut()[off_dst..off_dst + copy_bytes].copy_from_slice(&src.data()[off_src..off_src + copy_bytes]);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 盖印：越界与负偏移均按交集裁切，不越界访问。
    #[test]
    fn stamp_copies_with_clipping() {
        let red = [255u8, 0, 0, 255];
        let mut dst = Pixmap::new(8, 8).unwrap();
        dst.fill(tiny_skia::Color::BLACK);
        let mut src = Pixmap::new(4, 4).unwrap();
        src.fill(tiny_skia::Color::from_rgba8(255, 0, 0, 255));
        stamp(&mut dst, &src, 6, 6); // 右下角越界，只盖 2×2
        assert_eq!(&dst.data()[(6 * 8 + 6) * 4..(6 * 8 + 6) * 4 + 4], &red);
        assert_eq!(&dst.data()[0..4], &[0, 0, 0, 255]); // 未覆盖处保持黑色

        let mut dst2 = Pixmap::new(4, 4).unwrap();
        dst2.fill(tiny_skia::Color::BLACK);
        stamp(&mut dst2, &src, -2, -2); // 负偏移：src(2,2) 落到 dst(0,0)
        assert_eq!(&dst2.data()[0..4], &red);
    }

    /// 盖印支持透明与半透明像素（透明贴图二次编辑不应把透明区写成纯黑）。
    #[test]
    fn stamp_blends_transparent_pixels_without_black_box() {
        let mut dst = Pixmap::new(4, 4).unwrap();
        dst.fill(tiny_skia::Color::from_rgba8(200, 180, 160, 255));
        let mut src = Pixmap::new(2, 2).unwrap();
        src.data_mut().copy_from_slice(&[
            0, 0, 0, 0, // 全透明：保留底图
            20, 40, 60, 255, // 全不透明：直接覆盖
            100, 80, 60, 128, // 半透明：直通混合
            0, 0, 0, 0, // 全透明
        ]);
        stamp(&mut dst, &src, 1, 1);
        let px = |x: usize, y: usize| &dst.data()[(y * 4 + x) * 4..(y * 4 + x) * 4 + 4];
        assert_eq!(px(1, 1), &[200, 180, 160, 255], "全透明像素必须保留底图");
        assert_eq!(px(2, 1), &[20, 40, 60, 255], "全不透明像素应完整覆盖");
        // (100*128 + 200*127 + 127) / 255 = 150
        assert_eq!(px(1, 2), &[150, 130, 110, 255], "半透明像素应平滑融合");
        assert_eq!(px(2, 2), &[200, 180, 160, 255]);
    }

    /// 区域压暗：只改 r 内的 RGB，区域外与 alpha 一字不动。
    #[test]
    fn dim_region_only_touches_rect() {
        let mut p = Pixmap::new(8, 8).unwrap();
        p.fill(tiny_skia::Color::from_rgba8(200, 100, 50, 255));
        let r = SelRect { x: 2, y: 2, w: 3, h: 3 };
        dim_region(&mut p, r, 128);
        let px = |x: usize, y: usize| &p.data()[(y * 8 + x) * 4..(y * 8 + x) * 4 + 4];
        // 区域内：各通道乘 128/256，alpha 不变
        assert_eq!(px(2, 2), &[100, 50, 25, 255]);
        assert_eq!(px(4, 4), &[100, 50, 25, 255]);
        // 区域外（紧邻的 x=5 / y=5）：完全没动
        assert_eq!(px(5, 2), &[200, 100, 50, 255]);
        assert_eq!(px(2, 5), &[200, 100, 50, 255]);
        assert_eq!(px(0, 0), &[200, 100, 50, 255]);
    }

    /// 区域压暗：越界区域被裁切，不越界访问也不 panic。
    #[test]
    fn dim_region_clips_out_of_bounds() {
        let mut p = Pixmap::new(4, 4).unwrap();
        p.fill(tiny_skia::Color::from_rgba8(10, 20, 30, 255));
        dim_region(
            &mut p,
            SelRect {
                x: -4,
                y: -4,
                w: 6,
                h: 6,
            },
            128,
        );
        // 只到 (2,2)：左上 2×2 被压暗，其余保持原值
        assert_eq!(&p.data()[0..4], &[5, 10, 15, 255]);
        assert_eq!(&p.data()[(4 + 1) * 4..(4 + 1) * 4 + 4], &[5, 10, 15, 255]);
        assert_eq!(&p.data()[(2 * 4 + 2) * 4..(2 * 4 + 2) * 4 + 4], &[10, 20, 30, 255]);
        // 完全在屏外的区域：直接返回
        dim_region(
            &mut p,
            SelRect {
                x: 10,
                y: 10,
                w: 4,
                h: 4,
            },
            0,
        );
        assert_eq!(&p.data()[0..4], &[5, 10, 15, 255]);
    }

    #[test]
    fn protected_hint_rect_centers_on_active_monitor_with_negative_coords() {
        let ui = super::super::ui::Ui::from_dpi(96);
        // 双屏：左侧副屏 (-1920..0, 0..1080)，主屏 (0..1920, 0..1080)，虚拟画布原点 (-1920, 0)
        let left_mon = monitor_virtual_to_canvas(Some((-1920, 0, 0, 1080)), (-1920, 0), (3840, 1080));
        assert_eq!(
            left_mon,
            SelRect {
                x: 0,
                y: 0,
                w: 1920,
                h: 1080
            }
        );
        let right_mon = monitor_virtual_to_canvas(Some((0, 0, 1920, 1080)), (-1920, 0), (3840, 1080));
        assert_eq!(
            right_mon,
            SelRect {
                x: 1920,
                y: 0,
                w: 1920,
                h: 1080
            }
        );

        let text = "检测到微信防截屏保护，请在微信设置中关闭「演示屏幕时隐藏主窗口」";
        let r_left = protected_hint_rect(text, left_mon, ui);
        let r_right = protected_hint_rect(text, right_mon, ui);
        assert!((r_left.x + r_left.w / 2 - 960).abs() <= 2);
        assert!((r_right.x + r_right.w / 2 - (1920 + 960)).abs() <= 2);
        assert_eq!(r_left.y, ui.px(PROTECTED_TOP_MARGIN_BASE));
        assert_eq!(r_right.y, ui.px(PROTECTED_TOP_MARGIN_BASE));
    }

    #[test]
    fn protected_hint_resolve_switches_between_hover_and_selection_and_respects_blockers() {
        let wechat = crate::capture::protected::ProtectedWindow {
            rect: (100, 100, 500, 500),
            title: "微信".to_string(),
            process: "Weixin".to_string(),
            affinity: 0x11,
            occluders_above: Vec::new(),
        };
        let wins = [wechat];

        // 悬停态：光标在窗口内提示，移出即消失
        let hover_hit = resolve_protected_hint(&wins, None, Some((200, 200)), false);
        assert!(hover_hit.as_deref().is_some_and(|s| s.contains("微信")));
        assert_eq!(resolve_protected_hint(&wins, None, Some((20, 20)), false), None);

        // 选区态：改按选区重合 >= 25% 判定，不再受光标位置影响
        let overlap_sel = SelRect {
            x: 150,
            y: 150,
            w: 200,
            h: 200,
        };
        assert!(resolve_protected_hint(&wins, Some(overlap_sel), Some((10, 10)), false).is_some());
        let far_sel = SelRect {
            x: 600,
            y: 600,
            w: 200,
            h: 200,
        };
        assert_eq!(
            resolve_protected_hint(&wins, Some(far_sel), Some((200, 200)), false),
            None
        );

        // OCR / 文本编辑等阻塞态下立即让位
        assert_eq!(
            resolve_protected_hint(&wins, Some(overlap_sel), Some((200, 200)), true),
            None
        );
    }

    #[test]
    fn protected_hint_draws_amber_dot_and_stays_within_dirty_pad() {
        let text = "「msedge」已开启防截屏保护，系统将隐藏其窗口内容";
        for (dpi, pal) in [
            (96, &crate::theme::LIGHT),
            (96, &crate::theme::DARK),
            (192, &crate::theme::LIGHT),
            (192, &crate::theme::DARK),
        ] {
            let ui = super::super::ui::Ui::from_dpi(dpi);
            let mon = SelRect {
                x: 0,
                y: 0,
                w: 1600,
                h: 900,
            };
            let rect = protected_hint_rect(text, mon, ui);
            let mut pm = Pixmap::new(1600, 240).unwrap();
            pm.fill(tiny_skia::Color::TRANSPARENT);
            draw_protected_hint(&mut pm, rect, text, pal, ui);

            // 检查暖琥珀圆点 #C97A2B
            let cx = (rect.x as f32 + ui.f(PROTECTED_PAD_X_BASE) + ui.f(PROTECTED_DOT_R_BASE)).round() as u32;
            let cy = (rect.y as f32 + rect.h as f32 * 0.5).round() as u32;
            let dot_px = pm.pixel(cx, cy).unwrap();
            assert!(
                dot_px.red() > 180 && dot_px.green() > 100 && dot_px.blue() < 75 && dot_px.alpha() > 240,
                "圆点应为暖琥珀 #C97A2B，实际 {:?}",
                (dot_px.red(), dot_px.green(), dot_px.blue(), dot_px.alpha())
            );

            // 验证阴影与描边全部落在 PROTECTED_SHADOW_PAD 脏区内，离开保护窗口时零残影
            let dirty = expand_rect(rect, PROTECTED_SHADOW_PAD);
            for y in 0..pm.height() as i32 {
                for x in 0..pm.width() as i32 {
                    let inside = x >= dirty.x && x < dirty.x + dirty.w && y >= dirty.y && y < dirty.y + dirty.h;
                    if !inside {
                        let a = pm.pixel(x as u32, y as u32).unwrap().alpha();
                        assert_eq!(
                            a, 0,
                            "({x}, {y}) 像素越出 PROTECTED_SHADOW_PAD 脏区 ({dirty:?})，alpha={a}"
                        );
                    }
                }
            }
        }
    }

    /// 视觉验收：`cargo test protected_hint_visual_dump -- --ignored --nocapture`
    /// 输出浅色与深色两张 PNG 至 `%TEMP%\loupe-visual-qa\protected_hint_{light,dark}.png`，
    /// 同时展示微信专用提示与通用防截屏保护应用提示胶囊。
    #[test]
    #[ignore]
    fn protected_hint_visual_dump() {
        let dir = std::env::var_os("LOUPE_QA_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("loupe-visual-qa"));
        std::fs::create_dir_all(&dir).expect("创建 visual QA 目录失败");

        let wechat = crate::capture::protected::ProtectedWindow {
            rect: (0, 0, 800, 600),
            title: "微信".to_string(),
            process: "Weixin".to_string(),
            affinity: 0x11,
            occluders_above: Vec::new(),
        };
        let edge = crate::capture::protected::ProtectedWindow {
            rect: (0, 0, 800, 600),
            title: "Netflix".to_string(),
            process: "msedge".to_string(),
            affinity: 0x01,
            occluders_above: Vec::new(),
        };
        let wechat_text = crate::capture::protected::format_protected_hint(&wechat);
        let generic_text = crate::capture::protected::format_protected_hint(&edge);

        let ui = super::super::ui::Ui::from_dpi(192);
        let canvas_w = 1280i32;
        let canvas_h = 260i32;
        let top_slot = SelRect {
            x: 0,
            y: 18,
            w: canvas_w,
            h: 110,
        };
        let bot_slot = SelRect {
            x: 0,
            y: 128,
            w: canvas_w,
            h: 110,
        };
        let wechat_rect = protected_hint_rect(&wechat_text, top_slot, ui);
        let generic_rect = protected_hint_rect(&generic_text, bot_slot, ui);

        for (tag, pal, bg) in [
            ("light", &crate::theme::LIGHT, [236u8, 233, 226, 255]),
            ("dark", &crate::theme::DARK, [24u8, 24, 23, 255]),
        ] {
            let mut pm = Pixmap::new(canvas_w as u32, canvas_h as u32).unwrap();
            pm.fill(tiny_skia::Color::from_rgba8(bg[0], bg[1], bg[2], bg[3]));
            draw_protected_hint(&mut pm, wechat_rect, &wechat_text, pal, ui);
            draw_protected_hint(&mut pm, generic_rect, &generic_text, pal, ui);

            let path = dir.join(format!("protected_hint_{tag}.png"));
            crate::output::save_file(&pm, &path).expect("保存视觉 QA PNG 失败");
            println!("wrote {}", path.display());
        }
    }
}
