// SPDX-License-Identifier: GPL-3.0-only
//! 长截图会话每拍抓帧拼接，并向自动滚动提供位移结果和帧哈希。
//! 静帧可能来自加载停顿或滚动动画，自动滚动只能暂停，完成仍由用户触发。

use super::engine::{Canvas, FailKind, Step};
use super::preview::CropEdge;
use super::stitch::Params;
use crate::capture::RegionCapture;

/// 1:1 裁切放大镜所需的原分辨率局部像素带与裁切线几何信息。
#[derive(Debug, Clone)]
pub struct CropBand {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub cut_offset: i32,
    pub total_extent: u32,
    pub cut_px: u32,
    pub net_extent: u32,
    pub horizontal: bool,
    pub is_start_edge: bool,
}

/// 连续定位失败达到该拍数时在状态条提示恢复方向。
const FAIL_HINT: u32 = 2;
/// 手动上下裁剪每次调整的步长（像素）。
pub const MANUAL_CROP_STEP: u32 = 24;
/// 状态条短提示（如回滚自动裁剪、开关切换）的停留拍数（约 2 秒）。
const NOTICE_TICKS: u8 = 22;

/// 选区变更提交后的引擎处理结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegionChangeOutcome {
    /// 尚未拼出任何滚动段：直接按新选区重新采集首帧。
    RecapturedInitial,
    /// 已拼出内容且垂直于滚动方向的边长未变：保留已拼画布，重同步参考帧。
    PreservedCanvas,
    /// 已拼出内容且垂直于滚动方向的边长变化：按新选区清空重来。
    ResetCrossAxis,
}

/// 帧源抽象：截取当前视口帧。真实实现走屏幕抓取，测试实现模拟一个可滚动长页面
/// （无需 GUI 即可验证拼接循环）。
pub trait Source {
    /// 截取当前视口像素（长度 = w*h*4）。
    fn capture(&mut self) -> Result<Vec<u8>, String>;
}

/// 真实帧源：屏幕区域抓取。HDR 下跨帧复用抓帧会话。
pub struct ScreenSource {
    w: u32,
    h: u32,
    region: RegionCapture,
}

impl ScreenSource {
    pub fn new(x: i32, y: i32, w: u32, h: u32) -> Result<Self, String> {
        let region = RegionCapture::new(x, y, w, h)?;
        Ok(Self { w, h, region })
    }
}

impl Source for ScreenSource {
    fn capture(&mut self) -> Result<Vec<u8>, String> {
        let (w, h) = (self.w, self.h);
        let rgba = self.region.grab()?;
        if (w as usize).checked_mul(h as usize).and_then(|p| p.checked_mul(4)) != Some(rgba.len()) {
            return Err("抓帧尺寸不符".into());
        }
        Ok(rgba.to_vec())
    }
}

/// 把 `w×h` 的 RGBA 图转置成 `h×w`（行列互换）。
/// 横向长截图靠它复用纵向的拼接：横着滚的页面转置后就是竖着滚。
pub(super) fn transpose(rgba: &[u8], w: u32, h: u32) -> Vec<u8> {
    let (w, h) = (w as usize, h as usize);
    let mut out = vec![0u8; rgba.len()];
    for y in 0..h {
        let row = &rgba[y * w * 4..(y + 1) * w * 4];
        for (x, px) in row.as_chunks::<4>().0.iter().enumerate() {
            let at = (x * h + y) * 4;
            out[at..at + 4].copy_from_slice(px);
        }
    }
    out
}

/// 长截图会话状态。
pub struct Session {
    w: u32,
    h: u32,
    max_height: u32,
    /// 横向滚动：帧先转置再拼，导出时转回来。
    horizontal: bool,
    canvas: Canvas,
    /// 帧源（真实屏幕或测试模拟）。
    source: Box<dyn Source>,
    /// 是否已采集首帧（不能用 canvas.height()==0 判断：seed 只缓冲、高度仍为 0）。
    seeded: bool,
    /// 连续定位失败拍数（仅用于状态条提示）。
    fail_run: u32,
    height_limit: bool,
    pub(super) capture_failed: bool,
    pub finished: bool,
    pub cancelled: bool,
    /// 最近一条状态文本（调试/测试用）。
    pub status: String,
    /// 短时状态条提示（文本 + 剩余拍数），回滚裁剪或切换开关时在状态条短暂展示。
    notice: Option<(String, u8)>,
    /// 当前手动裁剪摘要（未裁剪时为空串）。
    crop_hint: String,
    /// 抓帧序号（调试用）。
    frame_seq: u32,
    /// 上一次定位失败时的帧哈希：画面完全静止时复用失败结论，避免每拍重跑全量匹配与无效重绘。
    last_failed_hash: Option<u64>,
}

impl Session {
    pub fn new(x: i32, y: i32, w: u32, h: u32, max_height: u32) -> Result<Self, String> {
        let source = ScreenSource::new(x, y, w, h)?;
        Self::with_source(Box::new(source), w, h, max_height)
    }

    /// 用指定帧源构造（测试注入模拟页面）。
    pub fn with_source(source: Box<dyn Source>, w: u32, h: u32, max_height: u32) -> Result<Self, String> {
        if w == 0 || h == 0 {
            return Err("长截图视口尺寸非法".into());
        }
        Ok(Self {
            w,
            h,
            max_height,
            horizontal: false,
            canvas: Canvas::new(w, Params::default(), max_height),
            source,
            seeded: false,
            fail_run: 0,
            height_limit: false,
            capture_failed: false,
            finished: false,
            cancelled: false,
            status: String::new(),
            notice: None,
            crop_hint: String::new(),
            frame_seq: 0,
            last_failed_hash: None,
        })
    }

    pub(super) fn last_fail(&self) -> Option<FailKind> {
        self.canvas.last_fail()
    }

    pub fn horizontal(&self) -> bool {
        self.horizontal
    }

    /// 切换横向 / 纵向。已经拼好的内容方向不对，只能丢掉重新开始。
    pub fn toggle_horizontal(&mut self) -> bool {
        let prev_auto_crop = self.canvas.auto_crop();
        self.horizontal = !self.horizontal;
        self.capture_failed = false;
        let width = if self.horizontal { self.h } else { self.w };
        self.canvas = Canvas::new(width, Params::default(), self.max_height);
        self.canvas.set_auto_crop(prev_auto_crop);
        self.seeded = false;
        self.fail_run = 0;
        self.height_limit = false;
        self.crop_hint.clear();
        let text = if self.horizontal {
            "已切横向"
        } else {
            "已切纵向"
        };
        self.notice = Some((text.into(), NOTICE_TICKS));
        self.horizontal
    }

    /// 选区变更提交：按当前拼接进度与横轴尺寸决定重采首帧、保留画布重同步或清空重来。
    pub fn apply_region_change(&mut self, x: i32, y: i32, w: u32, h: u32) -> Result<RegionChangeOutcome, String> {
        let source = ScreenSource::new(x, y, w, h)?;
        self.apply_region_change_with_source(Box::new(source), w, h)
    }

    /// 用指定帧源提交选区变更（事务性：先用新帧源抓帧并校验重叠，再原子提交帧源、尺寸与画布；
    /// 抓帧失败或同宽平移找不到可靠重叠时保持原画布与旧帧源 100% 完整可用）。
    pub fn apply_region_change_with_source(
        &mut self,
        mut source: Box<dyn Source>,
        new_w: u32,
        new_h: u32,
    ) -> Result<RegionChangeOutcome, String> {
        if new_w == 0 || new_h == 0 {
            return Err("长截图视口尺寸非法".into());
        }
        let expected_bytes = (new_w as usize)
            .checked_mul(new_h as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| "长截图视口尺寸溢出".to_string())?;
        let raw_frame = source.capture().map_err(|e| {
            self.set_notice(format!("选区抓帧失败：{e}"));
            e
        })?;
        if raw_frame.len() != expected_bytes {
            let err = "抓帧尺寸不符".to_string();
            self.set_notice(format!("选区抓帧失败：{err}"));
            return Err(err);
        }
        let frame = if self.horizontal {
            transpose(&raw_frame, new_w, new_h)
        } else {
            raw_frame
        };

        let has_stitched = self.canvas.can_undo();
        let same_cross_axis = if self.horizontal {
            new_h == self.h
        } else {
            new_w == self.w
        };
        let scroll_h = if self.horizontal { new_w } else { new_h };
        let cross_w = if self.horizontal { new_h } else { new_w };
        let prev_auto_crop = self.canvas.auto_crop();

        if !has_stitched {
            let mut next_canvas = Canvas::new(cross_w, Params::default(), self.max_height);
            next_canvas.set_auto_crop(prev_auto_crop);
            next_canvas.seed(&frame);
            let _ = next_canvas.push(&frame, scroll_h);
            self.source = source;
            self.capture_failed = false;
            self.w = new_w;
            self.h = new_h;
            self.canvas = next_canvas;
            self.seeded = true;
            self.fail_run = 0;
            self.height_limit = false;
            self.crop_hint.clear();
            self.frame_seq += 1;
            let msg = "选区已调整".to_string();
            self.status = msg.clone();
            self.notice = Some((msg, NOTICE_TICKS));
            return Ok(RegionChangeOutcome::RecapturedInitial);
        }

        if same_cross_axis {
            if let Err(err) = self.canvas.resync_reference(&frame, scroll_h) {
                self.set_notice(err.clone());
                return Err(err);
            }
            self.source = source;
            self.capture_failed = false;
            self.w = new_w;
            self.h = new_h;
            self.seeded = true;
            self.fail_run = 0;
            self.frame_seq += 1;
            self.refresh_crop_hint();
            let msg = "选区已调整".to_string();
            self.status = msg.clone();
            self.notice = Some((msg, NOTICE_TICKS));
            return Ok(RegionChangeOutcome::PreservedCanvas);
        }

        let mut next_canvas = Canvas::new(cross_w, Params::default(), self.max_height);
        next_canvas.set_auto_crop(prev_auto_crop);
        next_canvas.seed(&frame);
        let _ = next_canvas.push(&frame, scroll_h);
        self.source = source;
        self.capture_failed = false;
        self.w = new_w;
        self.h = new_h;
        self.canvas = next_canvas;
        self.seeded = true;
        self.fail_run = 0;
        self.height_limit = false;
        self.crop_hint.clear();
        self.frame_seq += 1;
        let msg = if self.horizontal {
            "高度已变，已重新开始"
        } else {
            "宽度已变，已重新开始"
        }
        .to_string();
        self.status = msg.clone();
        self.notice = Some((msg, NOTICE_TICKS));
        Ok(RegionChangeOutcome::ResetCrossAxis)
    }

    /// 抓取当前视口帧。
    fn capture(&mut self) -> Result<(Vec<u8>, u64), String> {
        let frame = self.source.capture()?;
        if (self.w as usize)
            .checked_mul(self.h as usize)
            .and_then(|p| p.checked_mul(4))
            != Some(frame.len())
        {
            return Err("抓帧尺寸不符".into());
        }
        let frame = if self.horizontal {
            transpose(&frame, self.w, self.h)
        } else {
            frame
        };
        self.frame_seq += 1;
        let mut hash = 0_u64;
        for &chunk in frame.as_chunks::<8>().0.iter().step_by(97) {
            hash = (hash ^ u64::from_le_bytes(chunk)).rotate_left(5);
        }
        if super::debug::enabled() {
            super::debug::log(&format!("capture#{} hash={hash:016x}", self.frame_seq));
        }
        // 首帧整屏 PNG 只在开发者模式下落盘（4K 编码几十 ms + 几 MB），
        // 路径跟日志同目录。
        if !self.seeded
            && super::debug::verbose()
            && super::debug::enabled()
            && let Some(size) = tiny_skia::IntSize::from_wh(self.w, self.h)
            && let Some(px) = tiny_skia::Pixmap::from_vec(frame.clone(), size)
        {
            let path = super::debug::log_dir().join("loupe-longshot-frame0.png");
            let _ = px.save_png(&path);
        }
        Ok((frame, hash))
    }

    /// 一拍（定时器回调）：首帧只缓冲，之后每拍抓帧拼接。
    /// 返回是否需要重绘状态条。
    pub fn tick(&mut self) -> bool {
        self.tick_sample().0
    }

    pub(super) fn tick_sample(&mut self) -> (bool, Option<(Step, u64)>) {
        if self.finished || self.cancelled || self.height_limit || self.capture_failed {
            return (false, None);
        }
        let (frame, hash) = match self.capture() {
            Ok(sample) => sample,
            Err(e) => {
                self.capture_failed = true;
                self.status = format!("抓屏暂停，{e}");
                return (true, None);
            }
        };
        if !self.seeded {
            self.canvas.seed(&frame);
            self.seeded = true;
            self.last_failed_hash = None;
            self.status = format!("{} px", self.display_extent());
            return (true, Some((Step::Still, hash)));
        }
        if self.last_failed_hash == Some(hash) && self.fail_run >= FAIL_HINT {
            return (false, Some((Step::Failed, hash)));
        }
        let step = self.canvas.push(&frame, if self.horizontal { self.w } else { self.h });
        self.last_failed_hash = matches!(step, Step::Failed).then_some(hash);
        self.on_step(&step);
        (true, Some((step, hash)))
    }

    fn on_step(&mut self, step: &Step) {
        match step {
            Step::Appended { rows, .. } => {
                self.fail_run = 0;
                self.notice = None;
                self.refresh_crop_hint();
                self.status = format!("{} px (+{rows})", self.canvas.height());
                super::debug::log(&format!("appended +{rows}, total {}", self.canvas.height()));
            }
            Step::Cropped { rows } => {
                self.fail_run = 0;
                let total = self.canvas.height();
                let msg = format!("已回滚裁去 {rows} px · 当前 {total} px");
                self.status = msg.clone();
                self.notice = Some((msg, NOTICE_TICKS));
                self.refresh_crop_hint();
                super::debug::log(&format!("cropped -{rows}, total {total}"));
            }
            Step::Still => {
                // 画面静止：之前的错位已不相关，清掉失败提示
                self.fail_run = 0;
                if let Some((_, ttl)) = self.notice.as_mut() {
                    *ttl = ttl.saturating_sub(1);
                    if *ttl == 0 {
                        self.notice = None;
                    }
                }
                self.status = format!("{} px", self.display_extent());
            }
            Step::Failed => {
                self.fail_run += 1;
                // 失败时引擎不推进参考帧，过滚时提示往回微滚对齐，避免误导用户越滚越远。
                self.status = self.failure_hint().to_string();
                super::debug::log(&format!("failed: locate mismatch ({:?})", self.canvas.last_fail()));
            }
            Step::Limit => {
                self.height_limit = true;
                self.status = "已达高度上限".to_string();
            }
        }
    }

    pub(super) fn at_height_limit(&self) -> bool {
        self.height_limit
    }

    /// 当前已拼高度（供状态条与预览窗使用）。
    pub fn height(&self) -> u32 {
        self.canvas.height()
    }

    /// 预期导出尺寸 `(宽, 高)`（已计入横向转置与手动上下裁剪，用于保存格式尺寸守卫）。
    pub fn output_dimensions(&self) -> (u32, u32) {
        let extent = if self.canvas.height() > 0 {
            self.canvas.cropped_height()
        } else {
            self.display_extent()
        };
        if self.horizontal {
            (extent, self.h)
        } else {
            (self.w, extent)
        }
    }

    /// 状态条静息态展示的当前拼接长度（纵向为高度，横向为宽度；尚未落盘首段时显示视口对应边长）。
    pub fn display_extent(&self) -> u32 {
        let h = self.canvas.height();
        if h > 0 {
            h
        } else if self.horizontal {
            self.w
        } else {
            self.h
        }
    }

    /// 显示一条短时状态条提示（如自动滚动暂停原因），在滚动恢复或超时后自动清除。
    pub(super) fn set_notice(&mut self, msg: impl Into<String>) {
        let text = msg.into();
        self.status = text.clone();
        self.notice = Some((text, NOTICE_TICKS));
    }

    /// 立即清除短时状态条提示，恢复默认紧凑尺寸读数。
    pub(super) fn clear_notice(&mut self) {
        self.notice = None;
    }

    /// 反向滚动自动裁剪是否开启。
    pub fn auto_crop(&self) -> bool {
        self.canvas.auto_crop()
    }

    /// 静默初始化反向滚动自动裁剪开关（从持久化配置恢复，不弹瞬时提示）。
    pub fn set_auto_crop_silent(&mut self, enabled: bool) {
        self.canvas.set_auto_crop(enabled);
    }

    /// 设置反向滚动自动裁剪开关。
    pub fn set_auto_crop(&mut self, enabled: bool) {
        self.canvas.set_auto_crop(enabled);
        let msg = if enabled {
            "自动裁剪已开"
        } else {
            "自动裁剪已关"
        }
        .to_string();
        self.status = msg.clone();
        self.notice = Some((msg, NOTICE_TICKS));
    }

    /// 切换反向滚动自动裁剪开关，返回切换后的状态。
    pub fn toggle_auto_crop(&mut self) -> bool {
        let next = !self.canvas.auto_crop();
        self.set_auto_crop(next);
        next
    }

    /// 手动顶部裁剪边距（像素）。
    pub fn crop_top(&self) -> u32 {
        self.canvas.crop_top()
    }

    /// 手动底部裁剪边距（像素）。
    pub fn crop_bottom(&self) -> u32 {
        self.canvas.crop_bottom()
    }

    /// 裁剪后净高度（像素）。
    #[allow(dead_code)]
    pub fn cropped_height(&self) -> u32 {
        self.canvas.cropped_height()
    }

    /// 底部裁去 24px（`J` / 状态条「裁底」左键）。
    pub fn trim_bottom(&mut self) -> bool {
        self.adjust_crop_bottom_by(MANUAL_CROP_STEP as i32)
    }

    /// 底部恢复 24px（`Shift+J` / 状态条「裁底」右键）。
    pub fn restore_bottom(&mut self) -> bool {
        self.adjust_crop_bottom_by(-(MANUAL_CROP_STEP as i32))
    }

    /// 顶部裁去 24px（`K` / 状态条「裁顶」左键）。
    pub fn trim_top(&mut self) -> bool {
        self.adjust_crop_top_by(MANUAL_CROP_STEP as i32)
    }

    /// 顶部恢复 24px（`Shift+K` / 状态条「裁顶」右键）。
    pub fn restore_top(&mut self) -> bool {
        self.adjust_crop_top_by(-(MANUAL_CROP_STEP as i32))
    }

    /// 直接设置顶部（横向为左侧）裁剪边距（像素，预览窗拖动裁切线用）。
    pub fn set_crop_top(&mut self, px: u32) -> bool {
        let changed = self.canvas.set_crop_top(px);
        self.on_manual_crop_changed(changed);
        changed
    }

    /// 直接设置底部（横向为右侧）裁剪边距（像素，预览窗拖动裁切线用）。
    pub fn set_crop_bottom(&mut self, px: u32) -> bool {
        let changed = self.canvas.set_crop_bottom(px);
        self.on_manual_crop_changed(changed);
        changed
    }

    /// 按任意像素步长增减顶部（横向为左侧）裁剪边距。
    pub fn adjust_crop_top_by(&mut self, delta: i32) -> bool {
        let changed = self.canvas.adjust_crop_top(delta);
        self.on_manual_crop_changed(changed);
        changed
    }

    /// 按任意像素步长增减底部（横向为右侧）裁剪边距。
    pub fn adjust_crop_bottom_by(&mut self, delta: i32) -> bool {
        let changed = self.canvas.adjust_crop_bottom(delta);
        self.on_manual_crop_changed(changed);
        changed
    }

    /// 重置手动上下裁剪为 0（`R`）。
    pub fn reset_crop(&mut self) -> bool {
        let changed = self.canvas.reset_crop();
        self.refresh_crop_hint();
        if changed {
            let msg = format!("已重置裁剪 · 当前 {} px", self.canvas.height());
            self.status = msg.clone();
            self.notice = Some((msg, NOTICE_TICKS));
        }
        changed
    }

    fn on_manual_crop_changed(&mut self, changed: bool) {
        self.refresh_crop_hint();
        if changed {
            self.notice = None;
            if self.crop_hint.is_empty() {
                self.status = format!("已恢复裁剪 · 当前 {} px", self.canvas.height());
            } else {
                self.status = self.crop_hint.clone();
            }
        }
    }

    fn refresh_crop_hint(&mut self) {
        let (t, b) = self.canvas.effective_crops();
        if t == 0 && b == 0 {
            self.crop_hint.clear();
        } else if self.horizontal {
            self.crop_hint = format!("裁剪 左{t} 右{b} · 净宽 {} px", self.canvas.cropped_height());
        } else {
            self.crop_hint = format!("裁剪 上{t} 下{b} · 净高 {} px", self.canvas.cropped_height());
        }
    }

    fn failure_hint(&self) -> &'static str {
        match self.canvas.last_fail() {
            Some(FailKind::LowTexture) => "纹理不足，回滚对齐上一帧",
            Some(FailKind::Overshoot) | None => "未找到重叠，回滚至上一帧",
        }
    }

    /// 生成整图缩略图（预览窗用）。
    pub fn thumbnail(&self, max_w: u32, max_h: u32) -> Option<tiny_skia::Pixmap> {
        if !self.horizontal {
            return self.canvas.thumbnail(max_w, max_h);
        }
        Self::turn_back(self.canvas.thumbnail(max_h, max_w)?)
    }

    /// 提取指定裁切边附近的全分辨率 1:1 局部像素带（O(band) 复杂度，不拷贝整张长图）。
    /// 纵向长图直接读取 `[cut_row - half_span .. cut_row + half_span)` 钳位后的行带；
    /// 横向长图仅对这一小段条带做转置还原回视觉横向坐标，使 `cut_offset` 对应精确 X 列。
    pub fn crop_loupe_band(&self, edge: CropEdge, half_span: u32) -> Option<CropBand> {
        let total = self.canvas.height();
        if total == 0 || half_span == 0 {
            return None;
        }
        let (crop_top, crop_bottom) = self.canvas.effective_crops();
        let net_extent = total.saturating_sub(crop_top + crop_bottom);
        let (is_start_edge, cut_px, cut_row) = match edge {
            CropEdge::Top => (true, crop_top, crop_top),
            CropEdge::Bottom => (false, crop_bottom, total.saturating_sub(crop_bottom)),
        };
        let band_start = cut_row.saturating_sub(half_span).min(total);
        let band_end = cut_row.saturating_add(half_span).min(total);
        let band_rows = band_end.saturating_sub(band_start);
        if band_rows == 0 {
            return None;
        }
        let (cw, ch, raw) = self.canvas.copy_row_band(band_start, band_rows)?;
        let cut_offset = (cut_row - band_start) as i32;
        if !self.horizontal {
            return Some(CropBand {
                width: cw,
                height: ch,
                rgba: raw,
                cut_offset,
                total_extent: total,
                cut_px,
                net_extent,
                horizontal: false,
                is_start_edge,
            });
        }
        let rgba = transpose(&raw, cw, ch);
        Some(CropBand {
            width: ch,
            height: cw,
            rgba,
            cut_offset,
            total_extent: total,
            cut_px,
            net_extent,
            horizontal: true,
            is_start_edge,
        })
    }

    /// 把转置着拼出来的图转回正常方向。
    fn turn_back(pm: tiny_skia::Pixmap) -> Option<tiny_skia::Pixmap> {
        let data = transpose(pm.data(), pm.width(), pm.height());
        tiny_skia::Pixmap::from_vec(data, tiny_skia::IntSize::from_wh(pm.height(), pm.width())?)
    }

    /// 是否有可撤销的段。
    pub fn can_undo(&self) -> bool {
        self.canvas.can_undo()
    }

    /// 状态条提示（空串 = 常规态显示紧凑实时尺寸）。
    pub fn hint(&self) -> &str {
        if self.cancelled {
            "已取消"
        } else if self.finished {
            "已完成"
        } else if self.capture_failed {
            if self.seeded {
                "抓屏暂停，可导出已拼内容或按 M 重选"
            } else {
                "抓屏暂停，按 M 重新选择区域"
            }
        } else if self.height_limit {
            "已达高度上限"
        } else if self.fail_run >= FAIL_HINT {
            self.failure_hint()
        } else if let Some((msg, _)) = &self.notice {
            msg.as_str()
        } else if !self.crop_hint.is_empty() {
            self.crop_hint.as_str()
        } else {
            ""
        }
    }

    /// 撤销最后一段。
    pub fn undo(&mut self) {
        if self.canvas.undo_last() {
            self.height_limit = false;
            self.fail_run = 0;
            self.notice = None;
            self.refresh_crop_hint();
            self.status = format!("已撤销，当前 {} px", self.canvas.height());
        } else {
            self.status = "没有可撤销的段".to_string();
        }
    }

    /// 导出拼接结果；失败返回错误文本。
    /// 若用户打开长截图后立刻完成（尚未触发第二拍），自动导出已采集的首帧而非报错空画布。
    pub fn result(&self) -> Result<tiny_skia::Pixmap, String> {
        let pm = match self.canvas.to_pixmap_or_seed() {
            Some(pm) => pm,
            None => {
                return Err(if self.capture_failed {
                    self.status.clone()
                } else {
                    "画布为空".into()
                });
            }
        };
        if self.horizontal {
            Self::turn_back(pm).ok_or_else(|| "画布转像素图失败".into())
        } else {
            Ok(pm)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_rejects_zero_size() {
        assert!(Session::new(0, 0, 0, 0, 30000).is_err());
        assert!(Session::new(10, 20, 100, 200, 30000).is_ok());
    }

    #[test]
    fn max_height_constant_sane() {
        // 高度上限已从配置传入，此处保留常量合理性断言。
        assert!(crate::settings::Config::default().longshot_max_height > 0);
    }

    /// 模拟一个可滚动长页面：拥有超过一屏的内容，每次抓帧前画面已按 STEP 像素下移
    /// （等价于用户在两拍之间滚动一次）。这能在无 GUI 下验证手动拼接整条链路。
    struct FakePage {
        page: Vec<u8>,
        w: u32,
        h: u32,
        offset: u32,
        step: u32,
        max_offset: u32,
    }

    impl FakePage {
        fn new(w: u32, h: u32, total: u32, step: u32) -> Self {
            // 每行内容由全局行号决定（保证行间可区分）
            let mut page = vec![0u8; (w * total * 4) as usize];
            for y in 0..total {
                for x in 0..w {
                    let o = ((y * w + x) * 4) as usize;
                    page[o] = (y & 0xff) as u8;
                    page[o + 1] = ((y >> 8) & 0xff) as u8;
                    page[o + 2] = ((x * 7 + y * 3) & 0xff) as u8;
                    page[o + 3] = 255;
                }
            }
            let max_offset = total.saturating_sub(h);
            Self {
                page,
                w,
                h,
                offset: 0,
                step,
                max_offset,
            }
        }

        fn window(&self) -> Vec<u8> {
            let stride = self.w as usize * 4;
            let start = self.offset as usize * stride;
            self.page[start..start + self.h as usize * stride].to_vec()
        }
    }

    impl Source for FakePage {
        fn capture(&mut self) -> Result<Vec<u8>, String> {
            let out = self.window();
            // 模拟用户在两拍之间滚一格（到底后停在最大偏移）。
            self.offset = (self.offset + self.step).min(self.max_offset);
            Ok(out)
        }
    }

    /// 手动模式端到端：逐拍滚动拼完整页，断言结果与原始长页面一致。
    /// 这是长截图核心链路的回归保护。
    #[test]
    fn manual_scroll_stitches_full_page() {
        let (w, h) = (64u32, 50u32);
        let (total, step) = (300u32, 20u32);
        let page = FakePage::new(w, h, total, step);
        let expect = page.page.clone();
        let mut s = Session::with_source(Box::new(page), w, h, 30000).expect("会话创建");

        // 首帧 seed + 覆盖整页所需的拍数（每拍画面下移 step 行）
        let ticks = ((total - h) / step) as usize + 4;
        for _ in 0..ticks {
            assert!(!s.cancelled);
            s.tick();
        }
        assert!(!s.finished, "手动模式不会自行结束");
        let img = s.result().expect("有拼接结果");
        assert!(
            (img.height() as i32 - total as i32).abs() <= step as i32,
            "拼接高度 {} 应接近整页高度 {}",
            img.height(),
            total
        );
        // 顶部若干行与页面顶部一致
        let stride = w as usize * 4;
        for y in 0..(h as usize / 2) {
            let o = y * stride;
            assert_eq!(
                &img.data()[o..o + stride],
                &expect[o..o + stride],
                "拼接图第 {y} 行应与页面一致"
            );
        }
    }

    /// 页面到底后继续抓帧：画布不再增长，且不会自动结束（由用户 Enter 收尾）。
    #[test]
    fn still_page_does_not_grow() {
        let page = FakePage::new(64, 50, 120, 20);
        let mut s = Session::with_source(Box::new(page), 64, 50, 30000).expect("会话创建");
        for _ in 0..40 {
            s.tick();
        }
        let settled = s.height();
        for _ in 0..10 {
            s.tick();
        }
        assert_eq!(s.height(), settled, "到底后画布不应继续增长");
        assert!(!s.finished, "手动模式不自动结束");
        assert_eq!(s.hint(), "", "到底后不应显示失败提示");
    }

    /// 撤销最后一段：高度回退，且无段可撤时不再变化。
    #[test]
    fn undo_removes_last_segment() {
        let page = FakePage::new(64, 50, 200, 20);
        let mut s = Session::with_source(Box::new(page), 64, 50, 30000).expect("会话创建");
        s.tick(); // 首帧 seed
        s.tick();
        s.tick();
        let before = s.height();
        assert!(s.can_undo(), "拼入内容后应可撤销");
        s.undo();
        assert!(s.height() < before, "撤销后高度应回退");
    }

    /// 图片较短（不足两屏）时，拼接不应崩溃，且高度接近单屏。
    #[test]
    fn short_page_does_not_crash() {
        let page = FakePage::new(64, 50, 55, 20);
        let mut s = Session::with_source(Box::new(page), 64, 50, 30000).expect("会话创建");
        for _ in 0..20 {
            s.tick();
        }
        let img = s.result().expect("有结果");
        assert!(img.height() >= 50 && img.height() <= 55 + 20);
    }

    /// 按预定轨迹滚动的模拟长页面：先向下滚 5 步超滚，再向回滚 2 步，验证自动裁剪端到端链路。
    struct ReverseFakePage {
        page: Vec<u8>,
        w: u32,
        h: u32,
        offsets: Vec<u32>,
        idx: usize,
    }

    impl ReverseFakePage {
        fn new(w: u32, h: u32, total: u32, offsets: Vec<u32>) -> Self {
            let mut page = vec![0u8; (w * total * 4) as usize];
            for y in 0..total {
                for x in 0..w {
                    let o = ((y * w + x) * 4) as usize;
                    page[o] = (y & 0xff) as u8;
                    page[o + 1] = ((y >> 8) & 0xff) as u8;
                    page[o + 2] = ((x * 7 + y * 3) & 0xff) as u8;
                    page[o + 3] = 255;
                }
            }
            Self {
                page,
                w,
                h,
                offsets,
                idx: 0,
            }
        }
    }

    impl Source for ReverseFakePage {
        fn capture(&mut self) -> Result<Vec<u8>, String> {
            let off = self.offsets[self.idx.min(self.offsets.len() - 1)];
            if self.idx + 1 < self.offsets.len() {
                self.idx += 1;
            }
            let stride = self.w as usize * 4;
            let start = off as usize * stride;
            Ok(self.page[start..start + self.h as usize * stride].to_vec())
        }
    }

    /// 反向滚动自动裁剪端到端：下滚 5 步后向回滚 2 步，结果高度与像素逐行匹配裁剪后页面。
    #[test]
    fn reverse_scroll_auto_crop_trims_exact_page() {
        let (w, h, step) = (64u32, 60u32, 20u32);
        // 首帧 0 -> 下滚 5 步到 100 -> 回滚 2 步到 60
        let offsets = vec![0, 20, 40, 60, 80, 100, 80, 60];
        let page = ReverseFakePage::new(w, h, 260, offsets.clone());
        let expect = page.page.clone();
        let mut s = Session::with_source(Box::new(page), w, h, 30000).expect("会话创建");
        assert!(s.auto_crop(), "自动裁剪默认应开启");

        for _ in 0..offsets.len() {
            s.tick();
        }
        let expected_h = 60 + h; // 回滚停在 offset=60，画布应覆盖 [0, 120)
        assert_eq!(s.height(), expected_h, "回滚后画布高度应精确等于裁剪高度");
        assert!(
            s.status.contains(&format!("已回滚裁去 {step} px")) && s.status.contains(&format!("当前 {expected_h} px")),
            "状态文案应反映回滚裁剪：{}",
            s.status
        );
        assert!(
            s.hint().contains("已回滚裁去"),
            "状态条提示应显示回滚信息：{}",
            s.hint()
        );

        let img = s.result().expect("导出结果");
        assert_eq!(img.height(), expected_h);
        let stride = w as usize * 4;
        assert_eq!(
            img.data(),
            &expect[..expected_h as usize * stride],
            "裁剪结果应逐像素一致"
        );
    }

    /// 关闭自动裁剪后，同样轨迹不会自动截断底部。
    #[test]
    fn reverse_scroll_disabled_does_not_auto_crop() {
        let (w, h) = (64u32, 60u32);
        let offsets = vec![0, 20, 40, 60, 80, 100, 80, 60];
        let page = ReverseFakePage::new(w, h, 260, offsets.clone());
        let mut s = Session::with_source(Box::new(page), w, h, 30000).expect("会话创建");
        assert!(!s.toggle_auto_crop(), "切换后应关闭自动裁剪");
        assert!(!s.auto_crop());

        for _ in 0..offsets.len() {
            s.tick();
        }
        assert!(s.height() >= 100 + h, "关闭自动裁剪后高度不应回退：{}", s.height());
        assert!(!s.status.contains("已回滚裁去"), "不应出现自动裁剪状态：{}", s.status);
    }

    /// 手动上下裁剪（J/K/Shift+J/Shift+K/R）：精确切图、保底 32px、重置归零。
    #[test]
    fn manual_crop_trims_restores_clamps_and_resets() {
        let (w, h) = (64u32, 60u32);
        let page = FakePage::new(w, h, 200, 30);
        let expect = page.page.clone();
        let mut s = Session::with_source(Box::new(page), w, h, 30000).expect("会话创建");
        // 首帧 seed + 3 次下滚：offset 0 -> 30 -> 60 -> 90，画布覆盖 [0, 150)
        for _ in 0..4 {
            s.tick();
        }
        assert_eq!(s.height(), 150);

        assert!(s.trim_bottom()); // 下裁 24 -> 净高 126
        assert!(s.trim_top()); // 上裁 24 -> 净高 102
        assert_eq!((s.crop_top(), s.crop_bottom(), s.cropped_height()), (24, 24, 102));
        assert!(
            s.hint().contains("裁剪 上24 下24"),
            "状态条应显示当前裁剪：{}",
            s.hint()
        );

        let img = s.result().expect("导出裁剪结果");
        let stride = w as usize * 4;
        assert_eq!(img.height(), 102);
        assert_eq!(img.data(), &expect[24 * stride..126 * stride], "手动裁剪像素应精确匹配");

        // 继续狂点下裁，必须保底 32px
        while s.trim_bottom() {}
        assert!(!s.trim_bottom());
        assert_eq!(s.cropped_height(), 32);

        // 恢复顶部与重置
        assert!(s.restore_top());
        assert_eq!(s.crop_top(), 0);
        assert!(s.reset_crop());
        assert_eq!((s.crop_top(), s.crop_bottom()), (0, 0));
        assert_eq!(s.result().expect("重置后导出").height(), 150);
    }

    /// 选区变更提交三分支：
    /// 1. 0 段时直接按新选区重采首帧；
    /// 2. 已拼接且同宽（纵向）时保留画布并重同步参考帧；
    /// 3. 已拼接且改宽时重置并提示重新开始。
    #[test]
    fn region_change_commit_branches_behave_accurately() {
        let (w, h) = (64u32, 60u32);
        let page = FakePage::new(w, h, 260, 25);
        let mut s = Session::with_source(Box::new(page), w, h, 30000).expect("会话创建");
        s.tick(); // 仅 seed，segments == 0
        assert!(!s.can_undo());

        // 分支 1：未拼接任何段 -> 按新尺寸直接重采首帧
        let page2 = FakePage::new(80, 50, 260, 20);
        let out = s
            .apply_region_change_with_source(Box::new(page2), 80, 50)
            .expect("重采首帧");
        assert_eq!(out, RegionChangeOutcome::RecapturedInitial);
        assert_eq!(s.height(), 50);
        assert!(!s.can_undo());

        // 向下滚两拍形成已拼接段
        s.tick();
        s.tick();
        assert!(s.can_undo());
        let before_h = s.height();
        assert!(before_h > 50);

        // 分支 2：已拼接且纵向同宽（w 仍为 80，顶部裁短 2px 到 [42, 90)）-> 保留画布并刷新参考帧
        let mut page3 = FakePage::new(80, 48, 260, 18);
        page3.offset = before_h - 48;
        let out = s
            .apply_region_change_with_source(Box::new(page3), 80, 48)
            .expect("同宽保留画布");
        assert_eq!(out, RegionChangeOutcome::PreservedCanvas);
        assert_eq!(s.height(), before_h, "同宽调整选区不得清空已拼画布");
        assert_eq!(s.hint(), "选区已调整");
        // 继续滚动可正常续接
        s.tick();
        assert_eq!(s.height(), before_h + 18, "重同步后继续滚动应精确续接 18 行新内容");

        // 分支 3：已拼接且宽度变化（80 -> 96）-> 重置画布并提示宽度已变
        let page4 = FakePage::new(96, 48, 260, 18);
        let out = s
            .apply_region_change_with_source(Box::new(page4), 96, 48)
            .expect("改宽重置");
        assert_eq!(out, RegionChangeOutcome::ResetCrossAxis);
        assert_eq!(s.height(), 48);
        assert!(!s.can_undo());
        assert_eq!(s.hint(), "宽度已变，已重新开始");
    }

    /// 过滚 -> 提示往回微滚对齐 -> 往回滚入重叠区无缝恢复拼接。
    #[test]
    fn session_overshoot_hints_scroll_back_and_recovers() {
        let (w, h) = (64u32, 80u32);
        // 0 -> 30 -> 过滚跳到 200（连续两拍触发提示）-> 往回滚到 70（与 30 重叠 40 行）-> 再下滚到 110
        let offsets = vec![0, 30, 200, 200, 70, 110];
        let page = ReverseFakePage::new(w, h, 320, offsets);
        let expect = page.page.clone();
        let mut s = Session::with_source(Box::new(page), w, h, 30000).expect("会话创建");

        s.tick(); // seed @ 0
        s.tick(); // append @ 30 (height 110)
        assert_eq!(s.height(), 110);

        s.tick(); // fail #1 @ 200
        s.tick(); // fail #2 @ 200 -> 显示准确过滚提示
        assert_eq!(s.height(), 110);
        assert_eq!(s.hint(), "未找到重叠，回滚至上一帧");

        s.tick(); // 回滚到 70 -> 恢复并追加 40 行
        assert_eq!(s.height(), 150);
        assert!(!s.hint().contains("未找到重叠"));

        s.tick(); // 继续滚到 110 -> 追加 40 行
        assert_eq!(s.height(), 190);
        let img = s.result().expect("导出");
        let stride = w as usize * 4;
        assert_eq!(img.data(), &expect[..190 * stride]);
    }

    /// 静息尺寸读数与短时提示自动恢复：未滚动时显示视口长度，滚动后显示已拼长度，
    /// 瞬时暂停提示在恢复拼接后立刻清除回默认空串。
    #[test]
    fn display_extent_and_transient_notice_auto_clear() {
        let (w, h) = (64u32, 80u32);
        let page = FakePage::new(w, h, 240, 25);
        let mut s = Session::with_source(Box::new(page), w, h, 30000).expect("会话创建");
        assert_eq!(s.display_extent(), h, "未滚动前应显示视口高度");
        assert_eq!(s.hint(), "");

        s.set_notice("自动滚动已暂停");
        assert_eq!(s.hint(), "自动滚动已暂停");

        s.tick(); // seed
        s.tick(); // append -> 立刻清除暂停提示
        assert_eq!(s.hint(), "", "恢复拼接后瞬时提示应自动清除");
        assert!(s.display_extent() > h, "滚动后应显示实时已拼高度");
    }

    /// 模拟一个可以左右滚动的宽页面：每列的颜色由它在整页里的列号决定。
    struct WidePage {
        w: u32,
        h: u32,
        total: u32,
        offset: u32,
        step: u32,
    }

    impl WidePage {
        fn column(x: u32) -> [u8; 4] {
            let v = x.wrapping_mul(2654435761);
            [(v >> 8) as u8, (v >> 16) as u8, (v >> 24) as u8, 255]
        }
    }

    impl Source for WidePage {
        fn capture(&mut self) -> Result<Vec<u8>, String> {
            let mut out = Vec::with_capacity((self.w * self.h * 4) as usize);
            for y in 0..self.h {
                for x in 0..self.w {
                    // 每行再混进一点行号，避免整张图只有一维信息
                    let mut px = Self::column(self.offset + x);
                    px[0] ^= (y % 7) as u8;
                    out.extend_from_slice(&px);
                }
            }
            self.offset = (self.offset + self.step).min(self.total - self.w);
            Ok(out)
        }
    }

    #[test]
    fn transpose_swaps_rows_and_columns_and_round_trips() {
        // 3×2：像素值 = 行 * 10 + 列
        let src: Vec<u8> = (0..2u8)
            .flat_map(|y| (0..3u8).flat_map(move |x| [y * 10 + x, 0, 0, 255]))
            .collect();
        let t = transpose(&src, 3, 2);
        let firsts: Vec<u8> = t.as_chunks::<4>().0.iter().map(|p| p[0]).collect();
        assert_eq!(firsts, [0, 10, 1, 11, 2, 12], "转置后是 2×3，按列读出");
        assert_eq!(transpose(&t, 2, 3), src);
    }

    #[test]
    fn horizontal_scroll_stitches_the_full_width() {
        let (w, h, total) = (200u32, 120u32, 900u32);
        let page = WidePage {
            w,
            h,
            total,
            offset: 0,
            step: 60,
        };
        let mut s = Session::with_source(Box::new(page), w, h, 30000).unwrap();
        assert!(s.toggle_horizontal());
        for _ in 0..40 {
            s.tick();
        }
        let img = s.result().expect("有拼接结果");
        assert_eq!(img.height(), h, "高度就是视口高度");
        assert_eq!(img.width(), total, "宽度拼满整页");
        for x in [0u32, 199, 200, 555, 899] {
            let px = img.pixel(x, 3).unwrap();
            let want = WidePage::column(x);
            assert_eq!((px.green(), px.blue()), (want[1], want[2]), "第 {x} 列");
        }
        let thumb = s.thumbnail(300, 100).expect("缩略图");
        assert!(thumb.width() > thumb.height(), "缩略图也是横的");

        // 切回纵向：之前拼的丢掉，重新开始
        assert!(!s.toggle_horizontal());
        assert_eq!(s.height(), 0);
    }

    #[test]
    fn crop_loupe_band_vertical_extracts_exact_rows_and_clamps_edges() {
        let (w, h) = (64u32, 60u32);
        let page = FakePage::new(w, h, 260, 30);
        let expect = page.page.clone();
        let mut s = Session::with_source(Box::new(page), w, h, 30000).expect("会话创建");
        // 未推送第二帧时画布高度为 0，应返回 None
        s.tick();
        assert!(s.crop_loupe_band(CropEdge::Top, 40).is_none());
        for _ in 0..5 {
            s.tick();
        }
        let total = s.height();
        assert!(total >= 180);
        let stride = w as usize * 4;

        // 顶部 0px 边界：band_start=0, cut_offset=0, height=half_span
        let top0 = s.crop_loupe_band(CropEdge::Top, 40).expect("顶边 0px 条带");
        assert_eq!((top0.width, top0.height, top0.cut_offset), (w, 40, 0));
        assert_eq!((top0.cut_px, top0.net_extent, top0.total_extent), (0, total, total));
        assert!(!top0.horizontal && top0.is_start_edge);
        assert_eq!(top0.rgba, &expect[..40 * stride]);

        // 顶裁 70px、底裁 50px 后检验中间条带精确像素与偏移
        assert!(s.set_crop_top(70));
        assert!(s.set_crop_bottom(50));
        let top = s.crop_loupe_band(CropEdge::Top, 30).expect("顶裁条带");
        assert_eq!((top.width, top.height, top.cut_offset), (w, 60, 30));
        assert_eq!((top.cut_px, top.net_extent), (70, total - 120));
        assert_eq!(top.rgba, &expect[40 * stride..100 * stride]);

        let bot = s.crop_loupe_band(CropEdge::Bottom, 30).expect("底裁条带");
        let cut_row = total - 50;
        assert_eq!((bot.width, bot.height, bot.cut_offset), (w, 60, 30));
        assert_eq!((bot.cut_px, bot.net_extent), (50, total - 120));
        assert!(!bot.is_start_edge);
        assert_eq!(
            bot.rgba,
            &expect[(cut_row - 30) as usize * stride..(cut_row + 30) as usize * stride]
        );
    }

    #[test]
    fn crop_loupe_band_horizontal_transposes_small_band_accurately() {
        let (w, h, total) = (180u32, 90u32, 600u32);
        let page = WidePage {
            w,
            h,
            total,
            offset: 0,
            step: 60,
        };
        let mut s = Session::with_source(Box::new(page), w, h, 30000).unwrap();
        assert!(s.toggle_horizontal());
        for _ in 0..20 {
            s.tick();
        }
        assert_eq!(s.height(), total);
        assert!(s.set_crop_top(120));
        assert!(s.set_crop_bottom(80));

        // 左裁 120px，half_span=40 -> 视觉 X 覆盖 [80, 160)，尺寸 80 × 90
        let left = s.crop_loupe_band(CropEdge::Top, 40).expect("横向左裁条带");
        assert!(left.horizontal && left.is_start_edge);
        assert_eq!((left.width, left.height, left.cut_offset), (80, h, 40));
        assert_eq!(
            (left.cut_px, left.net_extent, left.total_extent),
            (120, total - 200, total)
        );
        for bx in [0u32, 39, 40, 79] {
            let orig_x = 80 + bx;
            let o = ((5 * left.width + bx) * 4) as usize;
            let want = WidePage::column(orig_x);
            assert_eq!(
                (left.rgba[o + 1], left.rgba[o + 2], left.rgba[o + 3]),
                (want[1], want[2], 255),
                "横向条带列 bx={bx} 应匹配原图列 {orig_x}"
            );
        }

        // 右裁 80px，cut_row=520，half_span=40 -> 视觉 X 覆盖 [480, 560)
        let right = s.crop_loupe_band(CropEdge::Bottom, 40).expect("横向右裁条带");
        assert!(right.horizontal && !right.is_start_edge);
        assert_eq!((right.width, right.height, right.cut_offset), (80, h, 40));
        assert_eq!((right.cut_px, right.net_extent), (80, total - 200));
        for bx in [0u32, 39, 40, 79] {
            let orig_x = 480 + bx;
            let o = ((11 * right.width + bx) * 4) as usize;
            let want = WidePage::column(orig_x);
            assert_eq!(
                (right.rgba[o + 1], right.rgba[o + 2], right.rgba[o + 3]),
                (want[1], want[2], 255),
                "横向右裁条带列 bx={bx} 应匹配原图列 {orig_x}"
            );
        }
    }
}
