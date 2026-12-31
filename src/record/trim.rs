// SPDX-License-Identifier: GPL-3.0-only
//! 录后剪辑与重导出核心状态（PixPin VIP「录制剪辑」）：
//! 管理起止帧裁剪区间、播放头预览、倍速缩放（0.5× / 1× / 1.5× / 2×）、
//! 时间轴坐标映射与命中测试，以及 `CF_HDROP` 文件剪贴板写入。
//! 双行控制条绘制位于 `trim_ui`。

#[cfg(test)]
use std::mem::size_of;
use std::path::{Path, PathBuf};

#[cfg(test)]
use windows::Win32::UI::Shell::DROPFILES;

use super::RecordFormat;
use crate::overlay::geometry::SelRect;

pub use super::trim_ui::{
    TRIM_BAR_H_BASE, TRIM_BAR_W_BASE, render_trim_bar, render_trim_encoding_bar, timeline_geom, trim_buttons,
};

/// 导出与预览播放倍速档位。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackSpeed {
    Half,
    #[default]
    Normal,
    OneAndHalf,
    Double,
}

impl PlaybackSpeed {
    /// 界面分段选择顺序。
    pub const ALL: [PlaybackSpeed; 4] = [
        PlaybackSpeed::Half,
        PlaybackSpeed::Normal,
        PlaybackSpeed::OneAndHalf,
        PlaybackSpeed::Double,
    ];

    /// 界面显示标签。
    pub const fn label(self) -> &'static str {
        match self {
            PlaybackSpeed::Half => "0.5×",
            PlaybackSpeed::Normal => "1×",
            PlaybackSpeed::OneAndHalf => "1.5×",
            PlaybackSpeed::Double => "2×",
        }
    }

    /// 倍速倍率因子。
    pub const fn factor(self) -> f32 {
        match self {
            PlaybackSpeed::Half => 0.5,
            PlaybackSpeed::Normal => 1.0,
            PlaybackSpeed::OneAndHalf => 1.5,
            PlaybackSpeed::Double => 2.0,
        }
    }

    /// 按导出目标格式将单帧时长按倍速缩放并夹在编码器合法范围内（毫秒）。
    pub fn scale_delay_ms(self, delay_ms: u32, format: RecordFormat) -> u32 {
        let scaled = ((delay_ms.max(1) as f32) / self.factor()).round() as u32;
        let min_ms = match format {
            RecordFormat::Gif => 20,
            RecordFormat::Webp | RecordFormat::Mp4 => 16,
        };
        scaled.clamp(min_ms, 10_000)
    }

    /// 按倍速缩放预览播放单帧间隔（毫秒）。
    pub fn scale_preview_ms(self, delay_ms: u32) -> u32 {
        let scaled = ((delay_ms.max(16) as f32) / self.factor()).round() as u32;
        scaled.clamp(16, 2000)
    }
}

/// 时间轴当前可拖拽目标。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragTarget {
    StartHandle,
    EndHandle,
    Playhead,
}

/// 录后剪辑会话状态。
#[derive(Clone, Debug)]
pub struct TrimState {
    pub frame_count: usize,
    /// 累积时间轴（长度 = `frame_count + 1`），`cum_ms[i]` 为第 `i` 帧起始时刻（毫秒）。
    cum_ms: Vec<u64>,
    /// 裁剪起始帧索引（闭区间 `start..=end`）。
    pub start: usize,
    /// 裁剪结束帧索引（闭区间 `start..=end`）。
    pub end: usize,
    /// 当前预览播放头帧索引（恒在 `start..=end` 内）。
    pub playhead: usize,
    /// 当前选择的倍速。
    pub speed: PlaybackSpeed,
    /// 是否处于区间循环预览播放态。
    pub playing: bool,
    /// 当前正在拖拽的时间轴控件。
    pub dragging: Option<DragTarget>,
}

impl TrimState {
    /// 从逐帧时长数组构造剪辑状态。
    pub fn from_delays(delays_ms: &[u32]) -> Self {
        let n = delays_ms.len().max(1);
        let mut cum_ms = Vec::with_capacity(n + 1);
        cum_ms.push(0);
        let mut acc = 0u64;
        if delays_ms.is_empty() {
            cum_ms.push(80);
        } else {
            for &d in delays_ms {
                acc = acc.saturating_add(d.max(1) as u64);
                cum_ms.push(acc);
            }
        }
        Self {
            frame_count: n,
            cum_ms,
            start: 0,
            end: n - 1,
            playhead: 0,
            speed: PlaybackSpeed::Normal,
            playing: false,
            dragging: None,
        }
    }

    /// 设置起点手柄索引（自动保持 `0 <= start <= end`，并将播放头对齐到新起点预览）。
    pub fn set_start(&mut self, idx: usize) {
        self.start = idx.min(self.end);
        self.playhead = self.start;
    }

    /// 设置终点手柄索引（自动保持 `start <= end < frame_count`，并将播放头对齐到新终点预览）。
    pub fn set_end(&mut self, idx: usize) {
        let last = self.frame_count.saturating_sub(1);
        self.end = idx.clamp(self.start, last);
        self.playhead = self.end;
    }

    /// 拖动播放头（自动限制在 `[start, end]` 内）。
    pub fn set_playhead(&mut self, idx: usize) {
        self.playhead = idx.clamp(self.start, self.end);
    }

    /// 裁剪起点时间戳（毫秒）。
    pub fn start_ms(&self) -> u64 {
        self.cum_ms[self.start]
    }

    pub(super) fn playhead_ms(&self) -> u64 {
        self.cum_ms[self.playhead]
    }

    /// 裁剪终点时间戳（毫秒，含末帧显示时长）。
    pub fn end_ms(&self) -> u64 {
        self.cum_ms[self.end + 1]
    }

    /// 原始选中区间时长（毫秒）。
    pub fn trimmed_raw_ms(&self) -> u64 {
        self.end_ms().saturating_sub(self.start_ms())
    }

    /// 应用当前倍速后的导出总时长（毫秒）。
    pub fn trimmed_output_ms(&self) -> u64 {
        ((self.trimmed_raw_ms() as f64) / (self.speed.factor() as f64)).round() as u64
    }

    /// 当前播放头所在帧的预览延迟（毫秒，已按倍速缩放）。
    pub fn current_preview_delay_ms(&self) -> u32 {
        let raw = self.cum_ms[self.playhead + 1].saturating_sub(self.cum_ms[self.playhead]) as u32;
        self.speed.scale_preview_ms(raw)
    }

    /// 推进一帧预览（到末尾后自动回到 `start` 循环），返回新帧的预览延迟毫秒数。
    pub fn advance_playhead(&mut self) -> u32 {
        if self.end <= self.start || self.playhead >= self.end {
            self.playhead = self.start;
        } else {
            self.playhead += 1;
        }
        self.current_preview_delay_ms()
    }

    /// 格式化实时起止范围与倍速后时长：`00:01.2 – 00:08.5 · 7.3s`。
    pub fn format_time_range(&self) -> String {
        let start_s = format_mm_ss_tenths(self.start_ms());
        let end_s = format_mm_ss_tenths(self.end_ms());
        let dur_s = self.trimmed_output_ms() as f64 / 1000.0;
        format!("{start_s} \u{2013} {end_s} · {dur_s:.1}s")
    }
}

/// 格式化毫秒为 `MM:SS.d`（精确到 0.1 秒）。
pub fn format_mm_ss_tenths(ms: u64) -> String {
    let tenths_total = (ms + 50) / 100;
    let tenths = tenths_total % 10;
    let secs_total = tenths_total / 10;
    format!("{:02}:{:02}.{tenths}", secs_total / 60, secs_total % 60)
}

/// 裁剪并按倍速重算每帧时长：返回（起始帧下标, 待编码各帧的时长）。
pub fn export_plan(
    delays: &[u32],
    start: usize,
    end: usize,
    speed: PlaybackSpeed,
    format: RecordFormat,
) -> (usize, Vec<u32>) {
    if delays.is_empty() {
        return (0, Vec::new());
    }
    let last = delays.len() - 1;
    let s = start.min(last);
    let e = end.clamp(s, last);
    (
        s,
        delays[s..=e].iter().map(|d| speed.scale_delay_ms(*d, format)).collect(),
    )
}

/// 根据倍速调整后的帧时长估算 MP4 封装头帧率（1..=60 fps）。
pub fn effective_mp4_fps(delays: &[u32], fallback_fps: u32) -> u32 {
    if delays.is_empty() {
        return fallback_fps.clamp(1, 60);
    }
    let total_ms: u64 = delays.iter().map(|d| (*d).max(16) as u64).sum();
    let avg_ms = (total_ms as f64 / delays.len() as f64).max(16.0);
    (1000.0 / avg_ms).round().clamp(1.0, 60.0) as u32
}

/// 规范化用于 `CF_HDROP` 的绝对 Windows 文件路径（去除 `\\?\` 扩展前缀，兼容微信 / Discord / 资源管理器）。
pub fn normalize_drop_path(path: &Path) -> Result<PathBuf, String> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("解析当前目录失败：{e}"))?
            .join(path)
    };
    let s = abs.to_string_lossy().replace('/', "\\");
    if let Some(unc) = s.strip_prefix("\\\\?\\UNC\\") {
        return Ok(PathBuf::from(format!("\\\\{unc}")));
    }
    Ok(PathBuf::from(s.strip_prefix("\\\\?\\").unwrap_or(&s)))
}

/// 构造 `CF_HDROP` 载荷字节流：`DROPFILES`（20 字节，`fWide = TRUE`）+ UTF-16 路径 + 双 NUL 终止符。
pub fn build_hdrop_bytes(path: &Path) -> Result<Vec<u8>, String> {
    crate::output::clipboard::dropfiles_bytes(&[normalize_drop_path(path)?])
}

/// 将录屏输出文件以 `CF_HDROP` + `Preferred DropEffect (COPY)` 写入 Windows 剪贴板，
/// 写入后可直接在微信、Discord 或资源管理器中按 `Ctrl+V` 粘贴发送文件。
pub fn copy_file_to_clipboard(path: &Path) -> Result<(), String> {
    crate::output::clipboard::CopyTicket::begin(false).files(&build_hdrop_bytes(path)?)
}

/// 时间轴轨道几何（绘制与鼠标命中测试共用同一份坐标系）。
#[derive(Clone, Copy, Debug)]
pub struct TimelineGeom {
    pub track: SelRect,
    pub handle_w: i32,
}

impl TimelineGeom {
    /// 帧索引映射的有效水平范围 `[inner_left, inner_right]`，两侧预留左右手柄宽度防止重合。
    pub fn inner_bounds(&self) -> (i32, i32) {
        let left = self.track.x + self.handle_w;
        let right = (self.track.x + self.track.w - self.handle_w).max(left);
        (left, right)
    }

    /// 将帧索引映射到轨道内部水平像素坐标。
    pub fn frame_to_x(&self, idx: usize, frame_count: usize) -> i32 {
        let (left, right) = self.inner_bounds();
        if frame_count <= 1 || right <= left {
            return left;
        }
        let t = idx.min(frame_count - 1) as f32 / (frame_count - 1) as f32;
        left + ((right - left) as f32 * t).round() as i32
    }

    /// 将客户区水平坐标反算为最近帧索引。
    pub fn x_to_frame(&self, x: i32, frame_count: usize) -> usize {
        if frame_count <= 1 {
            return 0;
        }
        let (left, right) = self.inner_bounds();
        let span = (right - left).max(1) as f32;
        let t = ((x - left) as f32 / span).clamp(0.0, 1.0);
        (t * (frame_count - 1) as f32).round() as usize
    }

    /// 左起止手柄 `[` 矩形（右缘对齐 `start_x`）。
    pub fn start_handle_rect(&self, trim: &TrimState) -> SelRect {
        let sx = self.frame_to_x(trim.start, trim.frame_count);
        SelRect {
            x: sx - self.handle_w,
            y: self.track.y,
            w: self.handle_w,
            h: self.track.h,
        }
    }

    /// 右终止手柄 `]` 矩形（左缘对齐 `end_x`）。
    pub fn end_handle_rect(&self, trim: &TrimState) -> SelRect {
        let ex = if trim.frame_count <= 1 {
            self.inner_bounds().1
        } else {
            self.frame_to_x(trim.end, trim.frame_count)
        };
        SelRect {
            x: ex,
            y: self.track.y,
            w: self.handle_w,
            h: self.track.h,
        }
    }

    /// 播放头竖线水平像素坐标。
    pub fn playhead_x(&self, trim: &TrimState) -> i32 {
        if trim.frame_count <= 1 {
            let (l, r) = self.inner_bounds();
            (l + r) / 2
        } else {
            self.frame_to_x(trim.playhead, trim.frame_count)
        }
    }

    /// 命中测试：优先识别左右裁剪手柄（含 ±4px 容差），其次轨道播放头拖放。
    pub fn hit(&self, trim: &TrimState, x: i32, y: i32) -> Option<DragTarget> {
        let slop_y = 3;
        if y < self.track.y - slop_y || y >= self.track.y + self.track.h + slop_y {
            return None;
        }
        let sh = self.start_handle_rect(trim);
        let eh = self.end_handle_rect(trim);
        let slop_x = 4;
        let in_start = x >= sh.x - slop_x && x < sh.x + sh.w + slop_x;
        let in_end = x >= eh.x - slop_x && x < eh.x + eh.w + slop_x;
        if in_start && in_end {
            let mid = sh.x + sh.w;
            return Some(if x < mid {
                DragTarget::StartHandle
            } else {
                DragTarget::EndHandle
            });
        }
        if in_start {
            return Some(DragTarget::StartHandle);
        }
        if in_end {
            return Some(DragTarget::EndHandle);
        }
        if x >= self.track.x && x < self.track.x + self.track.w {
            return Some(DragTarget::Playhead);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlay::shape::rounded_rect;
    use crate::overlay::ui::Ui;
    use crate::record::bar::Button;
    use tiny_skia::Pixmap;

    fn ui100() -> Ui {
        Ui::from_dpi(96)
    }

    #[test]
    fn trim_range_clamps_and_maintains_invariants() {
        let mut t = TrimState::from_delays(&[100; 10]);
        assert_eq!((t.start, t.end, t.playhead), (0, 9, 0));
        assert_eq!(t.trimmed_raw_ms(), 1000);

        t.set_end(5);
        assert_eq!((t.start, t.end, t.playhead), (0, 5, 5));
        t.set_start(8);
        assert_eq!((t.start, t.end, t.playhead), (5, 5, 5));
        t.set_end(2);
        assert_eq!((t.start, t.end), (5, 5));
        t.set_end(99);
        assert_eq!((t.start, t.end), (5, 9));

        t.set_playhead(1);
        assert_eq!(t.playhead, 5);
        t.set_playhead(9);
        t.advance_playhead();
        assert_eq!(t.playhead, 5);
    }

    #[test]
    fn speed_scaling_and_export_clamping() {
        assert_eq!(PlaybackSpeed::Half.scale_delay_ms(100, RecordFormat::Gif), 200);
        assert_eq!(PlaybackSpeed::Normal.scale_delay_ms(100, RecordFormat::Gif), 100);
        assert_eq!(PlaybackSpeed::OneAndHalf.scale_delay_ms(150, RecordFormat::Webp), 100);
        assert_eq!(PlaybackSpeed::Double.scale_delay_ms(100, RecordFormat::Mp4), 50);
        assert_eq!(PlaybackSpeed::Double.scale_delay_ms(20, RecordFormat::Gif), 20);
        assert_eq!(PlaybackSpeed::Double.scale_delay_ms(20, RecordFormat::Webp), 16);
        assert_eq!(PlaybackSpeed::Double.scale_delay_ms(20, RecordFormat::Mp4), 16);

        let (start, exported) = export_plan(&[80; 5], 1, 3, PlaybackSpeed::Double, RecordFormat::Webp);
        assert_eq!(start, 1);
        assert_eq!(exported, [40; 3]);
        assert_eq!(effective_mp4_fps(&exported, 24), 25);
        assert_eq!(
            export_plan(&[80; 5], 9, 2, PlaybackSpeed::Normal, RecordFormat::Gif),
            (4, vec![80])
        );
        assert_eq!(
            export_plan(&[], 0, 0, PlaybackSpeed::Normal, RecordFormat::Gif),
            (0, vec![])
        );
    }

    #[test]
    fn timeline_hit_testing_and_handle_drag_never_collide() {
        let ui = ui100();
        let geom = timeline_geom(TRIM_BAR_W_BASE as i32, ui);
        let mut t = TrimState::from_delays(&[100; 20]);
        t.set_start(4);
        t.set_end(14);
        t.set_playhead(9);

        let sh = geom.start_handle_rect(&t);
        let eh = geom.end_handle_rect(&t);
        let cy = geom.track.y + geom.track.h / 2;
        assert_eq!(geom.hit(&t, sh.x + sh.w / 2, cy), Some(DragTarget::StartHandle));
        assert_eq!(geom.hit(&t, eh.x + eh.w / 2, cy), Some(DragTarget::EndHandle));
        assert_eq!(geom.hit(&t, geom.playhead_x(&t), cy), Some(DragTarget::Playhead));
        assert_eq!(
            geom.hit(&t, geom.playhead_x(&t), geom.track.y + geom.track.h + 10),
            None
        );

        t.set_end(4);
        let sh2 = geom.start_handle_rect(&t);
        let eh2 = geom.end_handle_rect(&t);
        assert_eq!(sh2.x + sh2.w, eh2.x);
        assert_eq!(geom.hit(&t, sh2.x + 2, cy), Some(DragTarget::StartHandle));
        assert_eq!(geom.hit(&t, eh2.x + eh2.w - 2, cy), Some(DragTarget::EndHandle));
    }

    #[test]
    fn trim_buttons_do_not_overlap_and_render_cleanly() {
        let ui = ui100();
        let w = ui.px(TRIM_BAR_W_BASE);
        let h = ui.px(TRIM_BAR_H_BASE);
        let btns = trim_buttons(w, h, ui, false);
        assert_eq!(btns.len(), 12);
        for (i, (a, _)) in btns.iter().enumerate() {
            assert!(a.x >= 0 && a.x + a.w <= w, "按钮越界：{a:?} (w={w})");
            for (b, _) in &btns[i + 1..] {
                let overlap = a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h;
                assert!(!overlap, "剪辑条按钮重叠：{a:?} vs {b:?}");
            }
        }

        let t = TrimState::from_delays(&[120; 12]);
        let mut px = Pixmap::new(w as u32, h as u32).unwrap();
        rounded_rect(
            &mut px,
            SelRect { x: 0, y: 0, w, h },
            ui.f(11.0),
            crate::theme::LIGHT.bg,
            Some(crate::theme::LIGHT.border),
        );
        render_trim_bar(
            &mut px,
            w,
            h,
            ui,
            &t,
            RecordFormat::Webp,
            false,
            Some(Button::TrimSave),
            Some(DragTarget::StartHandle),
            &crate::theme::LIGHT,
        );
        assert!(t.format_time_range().contains("00:00.0"));
        assert!(t.format_time_range().ends_with("1.4s"));

        // 剪辑编码进度态在多种 DPI 下正常绘制陶土进度填充且不越界
        for dpi in [96u32, 144, 192] {
            let scaled = Ui::from_dpi(dpi);
            let sw = scaled.px(TRIM_BAR_W_BASE);
            let sh = scaled.px(TRIM_BAR_H_BASE);
            let mut enc_px = Pixmap::new(sw as u32, sh as u32).unwrap();
            crate::overlay::barkit::bar_surface(
                &mut enc_px,
                SelRect {
                    x: 0,
                    y: 0,
                    w: sw,
                    h: sh,
                },
                11.0,
                scaled,
                &crate::theme::LIGHT,
            );
            render_trim_encoding_bar(
                &mut enc_px,
                sw,
                sh,
                scaled,
                &t,
                RecordFormat::Webp,
                42,
                12,
                0,
                &crate::theme::LIGHT,
            );
            // 第二行底部进度条应出现无色单色强调填充（浅色主题为深黑曜石色 `LIGHT.accent`）
            let row2_start = (scaled.px(55.0) as usize) * (sw as usize) * 4;
            let accent_pixels = enc_px.data()[row2_start..]
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|px| px[0] < 72 && px[1] < 72 && px[2] < 76 && px[3] > 200)
                .count();
            assert!(
                accent_pixels > 20,
                "dpi={dpi} 剪辑编码进度条应绘制强调填充：{accent_pixels}"
            );
        }
    }

    #[test]
    fn hdrop_payload_has_valid_dropfiles_header_and_double_nul() {
        let p = Path::new(r"\\?\C:\Users\Alice\Pictures\Loupe\demo.gif");
        let bytes = build_hdrop_bytes(p).expect("应构建合法 CF_HDROP 载荷");
        let hdr_len = size_of::<DROPFILES>();
        assert_eq!(hdr_len, 20);
        let p_files = u32::from_le_bytes(bytes[0..4].try_into().unwrap());
        let f_wide = u32::from_le_bytes(bytes[16..20].try_into().unwrap());
        assert_eq!(p_files, 20);
        assert_eq!(f_wide, 1);

        let units: Vec<u16> = bytes[hdr_len..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        assert!(units.ends_with(&[0, 0]), "CF_HDROP 必须以双 NUL 结尾");
        let decoded = String::from_utf16(&units[..units.len() - 2]).unwrap();
        assert_eq!(decoded, r"C:\Users\Alice\Pictures\Loupe\demo.gif");
    }
}
