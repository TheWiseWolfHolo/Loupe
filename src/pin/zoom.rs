// SPDX-License-Identifier: GPL-3.0-only
//! 滚轮缩放：图不大时每一步直接出最终画质；大图滚动中用最近邻预览，
//! 静止 120ms 后由 WM_TIMER 精修。窗口静止时无任何重绘。

use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetTimer, SetWindowPos};

use super::scale;
use super::window::{PinWindow, ZoomAnchor};

/// 防超放大内存爆炸（单边宽度与普通贴图单边上限）。
pub(super) const MAX_SIDE: u32 = 4096;
/// 超长贴图按需视口切片模式下的虚拟高度安全防溢出上限。
pub(super) const MAX_VIRTUAL_HEIGHT: u32 = 131_072;
pub(super) const SCALE_MIN: f32 = 0.1;
pub(super) const SCALE_MAX: f32 = 8.0;
/// 精修定时器 id（静止后双线性重绘）。窗口销毁后由系统自动清理。
pub(super) const TIMER_FINAL: usize = 1001;
/// 源图和目标都不超过这么多像素时，滚轮预览直接出最终画质。
/// 先最近邻、停手再精修会让画面在两种画质之间跳一下，小图没必要。
const SMOOTH_PREVIEW_PIXELS: u64 = 2_000_000;
/// 停止滚动多少毫秒后精修。
const FINALIZE_MS: usize = 120;

/// 记录取整前的有效倍率。反向滚动从尺寸上限立即退回，不积累超出范围的滚轮输入。
#[derive(Clone, Copy)]
pub(super) struct ZoomRequest {
    base: (u32, u32),
    size: (u32, u32),
    scale: f32,
}

impl ZoomRequest {
    fn new(base: (u32, u32), target: f32, tall: bool) -> Self {
        let (ow, oh) = (base.0.max(1) as f64, base.1.max(1) as f64);
        let height_cap = if tall { MAX_VIRTUAL_HEIGHT } else { MAX_SIDE };
        let max_s = (MAX_SIDE as f64 / ow).min(height_cap as f64 / oh).min(SCALE_MAX as f64);
        let floor = (super::border::MIN_INTERACTIVE_SIDE as f64 / ow.min(oh)).min(1.0);
        let min_s = (SCALE_MIN as f64).max(floor).min(max_s);
        let s = (target as f64).clamp(min_s, max_s);
        let w = ((ow * s).round() as u32).clamp(1, MAX_SIDE);
        let h = ((oh * s).round() as u32).clamp(1, height_cap);
        Self {
            base,
            size: (w, h),
            scale: s as f32,
        }
    }
}

impl PinWindow {
    fn plan_zoom(&self, target: f32) -> ZoomRequest {
        ZoomRequest::new(
            (self.original.width(), self.original.height()),
            target,
            self.scroll.height_cap.is_some(),
        )
    }

    fn requested_scale(&self) -> f32 {
        match self.zoom_request {
            Some(ZoomRequest { base, size, scale })
                if base == (self.original.width(), self.original.height()) && size == self.virtual_size() =>
            {
                scale
            }
            _ => self.scale(),
        }
    }

    /// 滚轮/连按缩放：更新尺寸（最近邻预览）并安排停止后的精修。折叠态不响应缩放。
    pub(super) fn rescale_preview(&mut self, factor: f32) {
        if self.is_collapsed() {
            return;
        }
        let target = self.requested_scale() * factor;
        let dir = if factor > 1.0001 {
            1
        } else if factor < 0.9999 {
            -1
        } else {
            0
        };
        if self.scale_to(target, true, dir) {
            unsafe {
                let _ = SetTimer(Some(self.hwnd()), TIMER_FINAL, FINALIZE_MS as u32, None);
            }
        }
    }

    /// 1% 精确步进缩放（加减 0.01，静止后精修）。
    pub(super) fn rescale_fine_step(&mut self, delta_pct: f32) {
        if self.is_collapsed() {
            return;
        }
        let raw_target = ((self.requested_scale() * 100.0).round() / 100.0) + delta_pct;
        let dir = if delta_pct > 0.0 {
            1
        } else if delta_pct < 0.0 {
            -1
        } else {
            0
        };
        if self.scale_to(raw_target.clamp(SCALE_MIN, SCALE_MAX), true, dir) {
            unsafe {
                let _ = SetTimer(Some(self.hwnd()), TIMER_FINAL, FINALIZE_MS as u32, None);
            }
        }
    }

    /// 中键单击一键重置 100% 原始尺寸（保持窗口中心不动）。
    pub(super) fn reset_scale_100(&mut self) {
        if self.is_collapsed() {
            return;
        }
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_FINAL);
        }
        self.preview_dirty = false;
        self.scale_to(1.0, false, 0);
        self.reselect_text();
        self.show_toast("缩放 100%");
    }

    /// 会话恢复专用：固定左上角 `(wx, wy)` 并缩放到目标倍率（不移动窗口左上角）。
    pub(super) fn scale_to_exact_at(&mut self, wx: i32, wy: i32, target_scale: f32) {
        let request = self.plan_zoom(target_scale);
        let (w, h) = request.size;
        if !self.apply_virtual_scale_frame(w, h, false) {
            return;
        }
        self.zoom_request = Some(request);
        self.preview_dirty = false;
        let (win_w, vh) = self.viewport_window_size();
        unsafe {
            let _ = SetWindowPos(
                self.hwnd(),
                Some(self.topmost_hwnd()),
                wx,
                wy,
                win_w as i32,
                vh as i32,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
        let _ = self.rebind();
    }

    /// 键盘单步缩放（`=` / `-`）：直接高质量重采样，无需先画一帧模糊预览。折叠态忽略。
    pub(super) fn zoom_step(&mut self, factor: f32) {
        if self.is_collapsed() {
            return;
        }
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_FINAL);
        }
        let dir = if factor > 1.0001 {
            1
        } else if factor < 0.9999 {
            -1
        } else {
            0
        };
        let target = self.requested_scale() * factor;
        if self.scale_to(target, false, dir) {
            self.preview_dirty = false;
            self.reselect_text();
        }
    }

    /// 精修：双线性/区域平均重采样（仅在存在待精修预览帧且非折叠态时执行）。
    pub(super) fn finalize_preview(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_FINAL);
        }
        if !self.is_collapsed() && self.preview_dirty {
            self.scale_to(self.requested_scale(), false, 0);
        }
        self.preview_dirty = false;
        self.reselect_text();
    }

    /// 缩放会清掉选字状态；文本贴图按新尺寸重新给出可选文字。
    fn reselect_text(&mut self) {
        if self.text.is_some() && !self.ocr_active() {
            self.start_quiet_ocr();
        }
    }

    /// 完整画布的最终画质缩放帧：缩小用区域平均，放大用锐化双线性；文本贴图再按新字号重新排字盖上去。
    fn resample_full_final(&self, w: u32, h: u32) -> Option<tiny_skia::Pixmap> {
        let mut out = scale::resample(&self.original, w, h)?;
        if let Some((card, base)) = &self.text {
            let s = w as f32 / self.original.width() as f32;
            card.paint_over(&mut out, (self.pad as f32 * s).round() as u32, base * s);
        }
        Some(out)
    }

    /// 供内部与外部模块（滤镜、标注显隐、边框、旋转、缩略图还原等）共用的最终画质重采样入口。
    /// 若当前处于按需视口切片模式且调用方传入当前缓存切片尺寸（如滤镜/标注刷新），则直接重采当前可见切片并保持切片模式。
    pub(super) fn resample_final(&self, w: u32, h: u32) -> Option<tiny_skia::Pixmap> {
        if self.scroll.sliced_mode
            && self.scaled.data().as_ptr() as usize == self.scroll.sliced_cache_ptr.get()
            && (w, h) == self.scroll.sliced_cache_dims.get()
            && w == self.scroll.virtual_w
            && h == self.scroll.viewport_h
        {
            let slice = super::scroll::resample_viewport_slice(
                &self.original,
                self.scroll.virtual_w,
                self.scroll.virtual_h,
                self.scroll.scroll_y,
                self.scroll.viewport_h,
                false,
            )?;
            self.scroll.mark_sliced_cache(&slice, &self.original);
            return Some(slice);
        }
        self.resample_full_final(w, h)
    }

    /// 将贴图更新到目标逻辑尺寸 `(w, h)`：
    /// - 超长贴图进入深放大或超大像素量时，自动切入按需视口切片重采样，绝不分配巨型整图画布；
    /// - 否则正常生成完整 `self.scaled` 帧并同步逻辑虚拟尺寸。
    pub(super) fn apply_virtual_scale_frame(&mut self, w: u32, h: u32, rough: bool) -> bool {
        let is_tall = self.scroll.height_cap.is_some();
        if super::scroll::should_use_viewport_slicing(is_tall, w, h) {
            self.scroll.virtual_w = w;
            self.scroll.virtual_h = h;
            let vh = self.scroll.sync_content_height(h);
            let sy = self.scroll.scroll_y;
            let Some(slice) = super::scroll::resample_viewport_slice(&self.original, w, h, sy, vh, rough) else {
                return false;
            };
            self.scaled = slice;
            self.scroll.sliced_mode = true;
            self.scroll.sliced_rough = rough;
            self.scroll.sliced_cache_key = Some((w, h, sy, vh, rough));
            self.scroll.mark_sliced_cache(&self.scaled, &self.original);
            true
        } else {
            let frame = if rough {
                scale::resample_nearest(&self.original, w, h)
            } else {
                self.resample_full_final(w, h)
            };
            let Some(frame) = frame else {
                return false;
            };
            self.scaled = frame;
            self.scroll.clear_sliced_mode(w, h);
            self.scroll.sync_content_height(h);
            true
        }
    }

    fn maybe_show_zoom_limit_toast(&mut self, zoom_in: bool) {
        let (cur_w, cur_h) = self.virtual_size();
        if let Some(msg) = zoom_limit_toast(
            self.original.width(),
            self.original.height(),
            cur_w,
            cur_h,
            zoom_in,
            self.scroll.height_cap.is_some(),
        ) {
            self.show_toast(msg);
        }
    }

    /// 重采样到目标缩放（鼠标所指的点保持不动，锚点严格基于图像内容框，不受外置滚动条槽开关影响）。
    /// 实际重绘时返回 `true`；触顶或触底无尺寸变化时给出清晰轻提示并返回 `false`。
    fn scale_to(&mut self, s: f32, preview: bool, zoom_dir: i8) -> bool {
        let is_tall = self.scroll.height_cap.is_some();
        let (cur_w, cur_h) = self.virtual_size();
        let (old_cw, old_vh) = self.content_view_size();
        let request = self.plan_zoom(s);
        let (w, h) = request.size;
        // 预览同尺寸跳过（滚轮微旋合并到相同取整尺寸）；若已达最大/最小缩放上限则给出轻提示
        if (preview || (zoom_dir != 0 && !self.preview_dirty)) && w == cur_w && h == cur_h {
            self.zoom_request = Some(request);
            if zoom_dir != 0 {
                self.maybe_show_zoom_limit_toast(zoom_dir > 0);
            }
            return false;
        }
        if self.text.is_some() {
            self.clear_ocr();
        }
        let pixels = |pw: u32, ph: u32| pw as u64 * ph as u64;
        let slicing = super::scroll::should_use_viewport_slicing(is_tall, w, h);
        let heavy =
            slicing || pixels(self.original.width(), self.original.height()).max(pixels(w, h)) > SMOOTH_PREVIEW_PIXELS;
        let rough = preview && heavy && self.text.is_none();
        if !self.apply_virtual_scale_frame(w, h, rough) {
            return false;
        }
        self.zoom_request = Some(request);
        if preview {
            self.preview_dirty = rough;
        }
        let (new_cw, vh) = self.content_view_size();
        // 以鼠标所在的点为中心缩放；鼠标不在贴图内容上（键盘缩放）时以内容框中心为准。
        // 锚点宽高严格使用内容视口 `(old_cw, old_vh) -> (new_cw, vh)`，确保外置滚动条槽出现/消失时窗口左缘绝不偏移。
        let (rect, cursor) = unsafe {
            let mut r = windows::Win32::Foundation::RECT::default();
            let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(self.hwnd(), &mut r);
            let mut pt = windows::Win32::Foundation::POINT::default();
            let _ = windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt);
            (r, (pt.x, pt.y))
        };
        let now = (rect.left, rect.top, old_cw as i32, old_vh as i32);
        let (x, y, anchor) = anchored_origin(now, cursor, self.zoom_anchor, (new_cw as i32, vh as i32));
        self.zoom_anchor = Some(anchor);
        self.move_to.set(Some((x, y)));
        let _ = self.rebind();
        true
    }
}

/// 纯函数：当缩放触及最大或最小倍率（尺寸未变化）时生成对应轻提示文案。
pub(super) fn zoom_limit_toast(
    orig_w: u32,
    orig_h: u32,
    cur_w: u32,
    cur_h: u32,
    zoom_in: bool,
    is_tall_pin: bool,
) -> Option<String> {
    if zoom_in {
        let max_sz = clamped_size_for_pin(orig_w, orig_h, SCALE_MAX, is_tall_pin);
        if (cur_w, cur_h) == max_sz {
            let pct = (cur_w as f32 / orig_w.max(1) as f32 * 100.0).round() as u32;
            return Some(format!("已达最大缩放 {pct}%"));
        }
    } else {
        let min_sz = clamped_size_for_pin(orig_w, orig_h, SCALE_MIN, is_tall_pin);
        if (cur_w, cur_h) == min_sz {
            return Some("已达最小缩放".into());
        }
    }
    None
}

/// 计算贴图缩放后的逻辑目标像素尺寸 `(virt_w, virt_h)`：
/// - 超长贴图（`is_tall_pin == true`）：走按需视口切片重采样，不再受 `orig_h <= MAX_SIDE` 或整图 32M 像素限制，
///   仅受宽度 `<= MAX_SIDE (4096)`、倍率 `SCALE_MIN..=SCALE_MAX` 与安全高度防溢出上限 `MAX_VIRTUAL_HEIGHT` 约束，
///   保证 `1000x3800` 与 `1000x20000` 长截图均可从 10% 顺滑放大至 400%+（4096px 宽）；
/// - 普通贴图（`is_tall_pin == false`）：沿用等比双边 `MAX_SIDE` 限幅。
pub(super) fn clamped_size_for_pin(orig_w: u32, orig_h: u32, target: f32, is_tall_pin: bool) -> (u32, u32) {
    ZoomRequest::new((orig_w, orig_h), target, is_tall_pin).size
}

/// 缩放后窗口左上角该放在哪：让锚点（鼠标所指的点，或窗口中心）在屏幕上保持不动。
/// `now` 是当前窗口矩形 `(x, y, w, h)`，`size` 是缩放后的尺寸。
/// 上一步的锚点在窗口没被动过、鼠标也没移动时沿用，这样连续缩放不会累积取整误差。
fn anchored_origin(
    now: (i32, i32, i32, i32),
    cursor: (i32, i32),
    previous: Option<ZoomAnchor>,
    size: (i32, i32),
) -> (i32, i32, ZoomAnchor) {
    let (left, top, rw, rh) = now;
    let inside = cursor.0 >= left && cursor.0 < left + rw && cursor.1 >= top && cursor.1 < top + rh;
    let cursor = inside.then_some(cursor);
    let anchor = match previous {
        Some(anchor) if anchor.set == now && anchor.cursor == cursor => anchor,
        _ => {
            let point = match cursor {
                Some((cx, cy)) => (cx as f32, cy as f32),
                None => (left as f32 + rw as f32 / 2.0, top as f32 + rh as f32 / 2.0),
            };
            ZoomAnchor {
                cursor,
                point,
                frac: (
                    (point.0 - left as f32) / rw.max(1) as f32,
                    (point.1 - top as f32) / rh.max(1) as f32,
                ),
                set: now,
            }
        }
    };
    let x = (anchor.point.0 - anchor.frac.0 * size.0 as f32).round() as i32;
    let y = (anchor.point.1 - anchor.frac.1 * size.1 as f32).round() as i32;
    let anchor = ZoomAnchor {
        set: (x, y, size.0, size.1),
        ..anchor
    };
    (x, y, anchor)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn clamped_size_uniform(w: u32, h: u32, target: f32) -> (u32, u32) {
        clamped_size_for_pin(w, h, target, false)
    }

    /// 鼠标指着贴图上四分之一处连续放大再缩回：那个点在屏幕上始终不动，窗口回到原位。
    #[test]
    fn zoom_keeps_the_point_under_the_cursor_fixed() {
        let cursor = (250, 140);
        let mut rect = (100, 100, 600, 160);
        let mut anchor = None;
        let sizes = [(660, 176), (726, 194), (799, 213), (726, 194), (660, 176), (600, 160)];
        for size in sizes {
            let (x, y, next) = anchored_origin(rect, cursor, anchor, size);
            // 鼠标所指位置占窗口的比例不变：横向 1/4，纵向 1/4
            let fx = (cursor.0 - x) as f32 / size.0 as f32;
            let fy = (cursor.1 - y) as f32 / size.1 as f32;
            assert!(
                (fx - 0.25).abs() < 0.005 && (fy - 0.25).abs() < 0.01,
                "{size:?}: {fx} {fy}"
            );
            rect = (x, y, size.0, size.1);
            anchor = Some(next);
        }
        assert_eq!(rect, (100, 100, 600, 160));
    }

    /// 鼠标不在贴图上（键盘缩放）：以窗口中心为锚，来回缩放不漂移。
    #[test]
    fn zoom_without_cursor_keeps_the_center() {
        let mut rect = (101, 100, 601, 301);
        let mut anchor = None;
        for size in [(661, 331), (727, 364), (661, 331), (601, 301)] {
            let (x, y, next) = anchored_origin(rect, (5000, 5000), anchor, size);
            assert!((2 * x + size.0 - 803).abs() <= 1 && (2 * y + size.1 - 501).abs() <= 1);
            rect = (x, y, size.0, size.1);
            anchor = Some(next);
        }
        assert_eq!(rect, (101, 100, 601, 301));
    }

    /// 窗口被拖走后旧锚点作废，从新位置重新取。
    #[test]
    fn stale_anchor_is_dropped_after_the_window_moves() {
        let (_, _, anchor) = anchored_origin((100, 100, 600, 300), (5000, 5000), None, (660, 330));
        let (x, y, _) = anchored_origin((900, 500, 660, 330), (5000, 5000), Some(anchor), (600, 300));
        assert_eq!((x, y), (930, 515));
    }

    /// 超长贴图缩放时必须等比夹紧到 MAX_SIDE，绝不能压扁纵横比。
    #[test]
    fn uniform_clamp_preserves_aspect_ratio_for_tall_and_wide_pins() {
        // 800x8000 长截图：原始纵横比 1:10
        let (w, h) = clamped_size_uniform(800, 8000, 0.9);
        assert_eq!(h, MAX_SIDE);
        assert!((w as f32 / h as f32 - 0.1).abs() < 0.002, "got {w}x{h}");

        // 8000x800 横长图：原始纵横比 10:1
        let (w, h) = clamped_size_uniform(8000, 800, 1.0);
        assert_eq!(w, MAX_SIDE);
        assert!((w as f32 / h as f32 - 10.0).abs() < 0.05, "got {w}x{h}");

        // 普通 16:9 放大超限时也保持 16:9
        let (w, h) = clamped_size_uniform(1920, 1080, 4.0);
        assert_eq!(w, MAX_SIDE);
        assert_eq!(h, 2304);

        // 滚动视口模式下的超长贴图（800x6000）允许在可读宽度下放大而不会被压成窄针
        let (sw, sh) = clamped_size_for_pin(800, 6000, 1.0, true);
        assert_eq!((sw, sh), (800, 6000));
        let (sw2, sh2) = clamped_size_for_pin(800, 6000, 1.2, true);
        assert_eq!((sw2, sh2), (960, 7200));
    }

    /// 超长贴图解除高度与 32M 总像素死锁：1000x3800 与 1000x20000 均可一路缩放到 400%+（4096px 宽）。
    #[test]
    fn tall_pin_zoom_reaches_400_percent_without_height_ceiling_trap() {
        // 1000x3800（原先 orig_h <= 4096 掉进 uniform 死锁在 107%）
        let (w_min, h_min) = clamped_size_for_pin(1000, 3800, 0.1, true);
        assert_eq!((w_min, h_min), (100, 380));
        let (w_400, h_400) = clamped_size_for_pin(1000, 3800, 4.0, true);
        assert_eq!((w_400, h_400), (4000, 15200));
        let (w_max, h_max) = clamped_size_for_pin(1000, 3800, 8.0, true);
        assert_eq!(w_max, MAX_SIDE);
        assert_eq!(h_max, 15565);

        // 1000x20000 超长截图（原先被 16384 / 32M 死锁在 ~82%-136%）
        let (lw, lh) = clamped_size_for_pin(1000, 20_000, 4.0, true);
        assert_eq!((lw, lh), (4000, 80_000));
        let (lw_max, lh_max) = clamped_size_for_pin(1000, 20_000, 8.0, true);
        assert_eq!(lw_max, MAX_SIDE);
        assert_eq!(lh_max, 81_920);

        // 1200x12000 同样直达 4096px 宽（341%）
        let (mw, mh) = clamped_size_for_pin(1200, 12_000, 5.0, true);
        assert_eq!(mw, MAX_SIDE);
        assert_eq!(mh, 40_960);

        // 极端细长图受 MAX_VIRTUAL_HEIGHT 防溢出保护
        let (_, extreme_h) = clamped_size_for_pin(200, 50_000, 8.0, true);
        assert!(extreme_h <= MAX_VIRTUAL_HEIGHT);

        // 触顶与触底轻提示文案准确
        assert_eq!(
            zoom_limit_toast(1024, 3800, 4096, 15200, true, true).as_deref(),
            Some("已达最大缩放 400%")
        );
        assert_eq!(
            zoom_limit_toast(1000, 3800, 100, 380, false, true).as_deref(),
            Some("已达最小缩放")
        );
        assert_eq!(zoom_limit_toast(1000, 3800, 1000, 3800, true, true), None);
    }
}
