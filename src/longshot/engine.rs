// SPDX-License-Identifier: GPL-3.0-only
//! 长截图拼接引擎：数据面，维护拼接画布、固定页眉/页脚、
//! 高度上限与撤销段历史。纯逻辑，不依赖窗口（滚动由 `scroll` 模块负责）。
//!
//! 帧流时序：`seed(首帧)` 仅缓冲；此后每帧 `push(frame, h)` 内部用上一帧做
//! 固定区域检测与条带定位。首帧直接入画布，页眉/页脚留到**第一次真实滚动**时
//! 再检测（第二帧通常还没滚，两帧完全相同、检测不出东西，会把页眉高判成 0）。
//!
//! `prev` 始终是「最后一次成功拼入画布的帧」：定位失败 / 无位移都不更新它，
//! 否则中间那段内容会永久丢掉。

use std::sync::Arc;

mod resync;

use super::rows::RowBuffer;
use super::static_mask::{StaticMask, TILE as STATIC_TILE};
use super::stitch::{self, HistorySigs, Params, Signs};

/// 检测粘滞侧栏所需的最小滚动位移（像素）：位移太小时「静止列」与「滚动列」分不开。
const MIN_MASK_SHIFT: u32 = 16;
/// 动态粘滞顶/底带确认所需的最小单拍位移（像素）：避免缓停尾拍 1~5px 误把正文当底栏裁掉。
const MIN_DYNAMIC_BAR_SHIFT: u32 = 6;
/// 静态列初检（前 3 次大步长滚动）后，每经历多少次大步长滚动做一次轻量复检，
/// 以捕获滚过首屏后才出现的粘滞目录栏或滚动条。
const LATE_MASK_CHECK_INTERVAL: u32 = 3;
/// 手动上下裁剪后最少保留的图像高度（像素）。
pub const MIN_CROPPED_HEIGHT: u32 = 32;
/// 反向滚动自动裁剪的最小回滚步长（像素），过滤极微小的滚轮抖动。
const MIN_CROP_STEP: u32 = 4;
/// 反向滚动检索深度倍率：在当前底部上方最多回溯 `4 * h` 行历史。
const REVERSE_SEARCH_MULT: u32 = 4;

/// 拼接画布：宽度固定为视口宽，高度随帧增长。
pub struct Canvas {
    w: u32,
    /// 内容区画布（不含固定页眉/页脚）。
    rows: RowBuffer,
    /// 内容区每行的原始签名历史（与 `rows` 同步增删，供反向滚动自动裁剪匹配）。
    history_sigs: HistorySigs,
    /// 首帧缓冲（首次 `push` 时入画布，页眉/页脚稍后检测）。
    first: Option<Vec<u8>>,
    /// 上一帧（固定区域检测与定位用）：始终是最后一次成功拼入的帧。
    prev: Vec<u8>,
    /// 上一帧的行签名（每拍只算新帧，省一半签名成本）。
    prev_sigs: Signs,
    /// 页眉/页脚是否已确认（首次出现真实滚动时检测一次）。
    fixed_done: bool,
    /// 要遮掉的静态列区间与填充色（粘滞侧栏 / 滚动条）：只在结果顶部保留一次。
    masks: Vec<(u32, u32, [u8; 4])>,
    /// 已发生的大步长滚动次数（前 3 次逐拍初检，后续按周期轻量复检迟到粘滞列）。
    mask_large_steps: u32,
    /// 连续微滚时用于静态列检测/释放的参考帧与累计位移。
    mask_probe_frame: Vec<u8>,
    mask_probe_accum: i32,
    /// 最近建立的滚动方向（`+1` 向下、`-1` 向上、`0` 未建立），用于周期表行防反向误锁。
    last_scroll_dir: i8,
    /// 二维静止/悬浮元素跟踪器（非贴边悬浮按钮、悬浮卡片、带投影粘滞栏的无遮挡像素修复）。
    static_mask: StaticMask,
    /// 已确认的固定页眉（首帧顶部行，最终置于画布顶部）。
    header: Vec<u8>,
    header_h: u32,
    /// 已确认的页脚区在最末次提交的底部视口中的像素。
    footer: Arc<[u8]>,
    footer_h: u32,
    /// 当前活跃视口帧中参与定位排重的页眉/页脚高度（选区重同步后可清零，但保留画布已录页眉/页脚）。
    scan_fixed_top: u32,
    scan_fixed_bottom: u32,
    /// `prev` 中行号 `r` 到 `rows` 内容区行号 `r + prev_to_canvas` 的偏移。
    prev_to_canvas: i64,
    /// 最近一次提交 `prev` 时生效的顶部/底部排除高度（含首屏固定区与动态粘滞带）。
    prev_eff_top: u32,
    prev_eff_bottom: u32,
    /// `prev` 自身最近一次向画布底部追加 / 顶部前置的行数（供次拍剔除初现动态浮栏）。
    prev_last_append: u32,
    prev_last_prepend: u32,
    /// 最近一次定位失败原因（供状态条给出准确恢复提示，成功/静止后清空）。
    last_fail: Option<FailKind>,
    params: Params,
    max_height: u32,
    /// 反向滚动自动裁剪开关（默认开启）。
    auto_crop: bool,
    /// 手动顶部裁剪边距（像素，导出 `to_pixmap` 时生效）。
    crop_top: u32,
    /// 手动底部裁剪边距（像素，导出 `to_pixmap` 时生效）。
    crop_bottom: u32,
    /// 连续无位移帧数（达到上限即到底）。
    pub still_run: u32,
    /// 已拼内容行数（不含页眉/页脚）。
    pub content_rows: u32,
    /// 段历史，向底部追加时保存撤销所需的上一版页脚。
    segments: Vec<Segment>,
    /// 已处理的帧数（只用于调试抽样落盘）。
    pushes: u32,
}

struct Segment {
    prepended: bool,
    rows: u32,
    prior_footer: Option<Arc<[u8]>>,
}

/// 定位失败原因（供状态条给出准确恢复提示，避免过滚时误导用户继续滚动）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailKind {
    /// 画面大幅变化且与上一参考帧无重叠（滚过头 / 跳屏）：应向回微滚对齐。
    Overshoot,
    /// 画面变化极小或有效纹理行不足（大面积空白 / 低纹理区域）。
    LowTexture,
}

/// 单步结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// 成功拼入一段。`offset` 本帧相对上一帧滚动像素（>0 向下），`rows` 新增行数。
    Appended { offset: i32, rows: u32 },
    /// 检测到用户向回滚动，自动从画布底部裁去多余的 `rows` 行。
    Cropped { rows: u32 },
    /// 无位移（到页底或用户未滚）。
    Still,
    /// 定位失败（画面变化太快 / 内容不连续）。
    Failed,
    /// 已达高度上限。
    Limit,
}

impl Canvas {
    pub fn new(w: u32, params: Params, max_height: u32) -> Self {
        Self {
            w,
            rows: RowBuffer::new(w),
            history_sigs: HistorySigs::new(),
            first: None,
            prev: Vec::new(),
            prev_sigs: Signs::default(),
            fixed_done: false,
            masks: Vec::new(),
            mask_large_steps: 0,
            mask_probe_frame: Vec::new(),
            mask_probe_accum: 0,
            last_scroll_dir: 0,
            static_mask: StaticMask::new(w, 0),
            header: Vec::new(),
            header_h: 0,
            footer: Arc::default(),
            footer_h: 0,
            scan_fixed_top: 0,
            scan_fixed_bottom: 0,
            prev_to_canvas: 0,
            prev_eff_top: 0,
            prev_eff_bottom: 0,
            prev_last_append: 0,
            prev_last_prepend: 0,
            last_fail: None,
            params,
            max_height,
            auto_crop: true,
            crop_top: 0,
            crop_bottom: 0,
            still_run: 0,
            content_rows: 0,
            segments: Vec::new(),
            pushes: 0,
        }
    }

    pub fn height(&self) -> u32 {
        self.header_h + self.content_rows + self.footer_h
    }

    pub fn last_fail(&self) -> Option<FailKind> {
        self.last_fail
    }

    pub fn auto_crop(&self) -> bool {
        self.auto_crop
    }

    pub fn set_auto_crop(&mut self, enabled: bool) {
        self.auto_crop = enabled;
    }

    pub fn crop_top(&self) -> u32 {
        self.crop_top
    }

    pub fn crop_bottom(&self) -> u32 {
        self.crop_bottom
    }

    /// 实际生效的上下裁剪量（始终保证至少保留 `MIN_CROPPED_HEIGHT` 高度）。
    pub fn effective_crops(&self) -> (u32, u32) {
        let total = self.height();
        let max_trim = total.saturating_sub(MIN_CROPPED_HEIGHT);
        let top = self.crop_top.min(max_trim);
        let bottom = self.crop_bottom.min(max_trim.saturating_sub(top));
        (top, bottom)
    }

    /// 应用手动上下裁剪后的净高度（像素）。
    pub fn cropped_height(&self) -> u32 {
        let (top, bottom) = self.effective_crops();
        self.height().saturating_sub(top + bottom)
    }

    /// 直接设置顶部裁剪量（像素，钳位保底 `MIN_CROPPED_HEIGHT`），返回是否发生变化。
    pub fn set_crop_top(&mut self, value: u32) -> bool {
        let prev = self.crop_top;
        let max_trim = self.height().saturating_sub(MIN_CROPPED_HEIGHT);
        let avail = max_trim.saturating_sub(self.crop_bottom);
        self.crop_top = value.min(avail);
        self.crop_top != prev
    }

    /// 直接设置底部裁剪量（像素，钳位保底 `MIN_CROPPED_HEIGHT`），返回是否发生变化。
    pub fn set_crop_bottom(&mut self, value: u32) -> bool {
        let prev = self.crop_bottom;
        let max_trim = self.height().saturating_sub(MIN_CROPPED_HEIGHT);
        let avail = max_trim.saturating_sub(self.crop_top);
        self.crop_bottom = value.min(avail);
        self.crop_bottom != prev
    }

    /// 增减顶部裁剪量（正数加裁，负数恢复），返回是否发生变化。
    pub fn adjust_crop_top(&mut self, delta: i32) -> bool {
        let prev = self.crop_top;
        if delta >= 0 {
            let max_trim = self.height().saturating_sub(MIN_CROPPED_HEIGHT);
            let avail = max_trim.saturating_sub(self.crop_bottom);
            self.crop_top = self.crop_top.saturating_add(delta as u32).min(avail);
        } else {
            self.crop_top = self.crop_top.saturating_sub(delta.unsigned_abs());
        }
        self.crop_top != prev
    }

    /// 增减底部裁剪量（正数加裁，负数恢复），返回是否发生变化。
    pub fn adjust_crop_bottom(&mut self, delta: i32) -> bool {
        let prev = self.crop_bottom;
        if delta >= 0 {
            let max_trim = self.height().saturating_sub(MIN_CROPPED_HEIGHT);
            let avail = max_trim.saturating_sub(self.crop_top);
            self.crop_bottom = self.crop_bottom.saturating_add(delta as u32).min(avail);
        } else {
            self.crop_bottom = self.crop_bottom.saturating_sub(delta.unsigned_abs());
        }
        self.crop_bottom != prev
    }

    /// 清零手动上下裁剪量，返回是否有变化。
    pub fn reset_crop(&mut self) -> bool {
        let changed = self.crop_top != 0 || self.crop_bottom != 0;
        self.crop_top = 0;
        self.crop_bottom = 0;
        changed
    }

    /// 画布高度收缩（撤销或自动回滚裁剪）后收敛手动裁剪边距，确保至少保留 `MIN_CROPPED_HEIGHT`。
    fn clamp_crops(&mut self) {
        let max_trim = self.height().saturating_sub(MIN_CROPPED_HEIGHT);
        let sum = self.crop_top.saturating_add(self.crop_bottom);
        if sum > max_trim {
            let excess = sum - max_trim;
            let cut_b = excess.min(self.crop_bottom);
            self.crop_bottom -= cut_b;
            let rem = excess - cut_b;
            self.crop_top = self.crop_top.saturating_sub(rem);
        }
    }

    fn has_down_segments(&self) -> bool {
        self.segments.iter().any(|segment| !segment.prepended)
    }

    /// 末尾连续向下段可安全裁去的总行数（绝不裁破最初的视口内容）。
    fn trailing_down_rows(&self, content_h: u32) -> u32 {
        let mut sum = 0u32;
        for segment in self.segments.iter().rev() {
            if segment.prepended {
                break;
            }
            sum = sum.saturating_add(segment.rows);
        }
        sum.min(self.content_rows.saturating_sub(content_h))
    }

    /// 缓冲首帧。画布实际在第二次推帧时建立。
    pub fn seed(&mut self, frame: &[u8]) {
        self.first = Some(frame.to_vec());
    }

    /// 处理一帧。`frame` 与上一帧同尺寸（宽 `w`、高 `h`）。
    pub fn push(&mut self, frame: &[u8], h: u32) -> Step {
        // 首帧推入：整帧先入画布。页眉/页脚留到第一次真实滚动时再检测
        //（此刻用户通常还没滚动，两帧完全相同，检测不出来）。
        if let Some(first) = self.first.take() {
            self.rows.append(&first, 0, h);
            self.prev_sigs = Signs::new(&first, self.w, h);
            self.history_sigs.append_from(&self.prev_sigs, 0, h);
            self.content_rows = self.rows.height();
            self.prev = first;
            self.prev_to_canvas = 0;
            self.prev_eff_top = 0;
            self.prev_eff_bottom = 0;
            self.prev_last_append = h;
            self.prev_last_prepend = 0;
            self.static_mask = StaticMask::new(self.w, h);
        }
        self.push_inner(frame, h)
    }

    /// 首次出现真实滚动时：先按「检测出的页眉/页脚」定位，再用真实滚动位移反验固定带边界
    /// （防止首拍 3~5px 微动把低频正文误锁成上百行页眉）；失败则退回不排除固定区域的定位。
    fn locate_first(&mut self, ns: &Signs, h: u32) -> stitch::Match {
        let p = self.params;
        let (t, b) = stitch::fixed_regions(&self.prev_sigs, ns, h, &p);
        // 单边放宽至 40% 屏高、双边合计不超过 60% 且保留 >= 24px 内容区，兼顾高顶栏+底栏场景。
        let cap = (h * 2) / 5;
        let sum_cap = (h * 3) / 5;
        if (t > 0 || b > 0) && t <= cap && b <= cap && t + b <= sum_cap && t + b + 24 <= h {
            let m = stitch::locate_smart(&self.prev_sigs, ns, self.w, h, t, b, &self.masks, 0, &p);
            if m.confident && m.offset != 0 {
                let (vt, vb) = stitch::verify_fixed_bands_by_shift(&self.prev_sigs, ns, h, t, b, m.offset, p.min_fixed);
                if (vt, vb) == (t, b) {
                    self.adopt_fixed(vt, vb);
                    self.fixed_done = true;
                    return m;
                }
                let vm = stitch::locate_smart(&self.prev_sigs, ns, self.w, h, vt, vb, &self.masks, 0, &p);
                if vm.confident && vm.offset != 0 {
                    if vt > 0 || vb > 0 {
                        self.adopt_fixed(vt, vb);
                    }
                    self.fixed_done = true;
                    return vm;
                }
            }
        }
        let m = stitch::locate_smart(&self.prev_sigs, ns, self.w, h, 0, 0, &self.masks, 0, &p);
        if m.confident && m.offset != 0 {
            self.fixed_done = true;
        }
        m
    }

    /// 把画布（此时只有首帧）顶部 `t` 行、底部 `b` 行划为页眉/页脚。
    fn adopt_fixed(&mut self, t: u32, b: u32) {
        let stride = self.w as usize * 4;
        if t > 0 {
            self.header = self.prev[..t as usize * stride].to_vec();
            self.header_h = t;
            self.scan_fixed_top = t;
            self.rows.remove_top(t);
            self.history_sigs.remove_top(t);
        }
        if b > 0 {
            self.footer = Arc::from(&self.prev[self.prev.len() - b as usize * stride..]);
            self.footer_h = b;
            self.scan_fixed_bottom = b;
            self.rows.remove_bottom(b);
            self.history_sigs.remove_bottom(b);
        }
        self.content_rows = self.rows.height();
        self.prev_to_canvas = -i64::from(t);
        self.prev_eff_top = t;
        self.prev_eff_bottom = b;
        self.prev_last_append = self.content_rows;
        self.prev_last_prepend = 0;
    }

    fn update_footer(&mut self, frame: &[u8]) {
        if self.scan_fixed_bottom != 0 && self.footer_h == self.scan_fixed_bottom {
            let len = self.footer_h as usize * self.w as usize * 4;
            if frame.len() >= len {
                let latest = &frame[frame.len() - len..];
                if self.footer.as_ref() != latest {
                    self.footer = Arc::from(latest);
                }
            }
        }
    }

    /// 截断画布底部 `delta` 行并同步收缩末尾向下段历史。
    fn trim_bottom_rows(&mut self, delta: u32) {
        self.rows.remove_bottom(delta);
        self.history_sigs.remove_bottom(delta);
        self.content_rows = self.rows.height();
        let mut rem = delta;
        while rem > 0 {
            match self.segments.last_mut() {
                Some(segment) if !segment.prepended && segment.rows > rem => {
                    segment.rows -= rem;
                    rem = 0;
                }
                Some(segment) if !segment.prepended => {
                    rem -= segment.rows;
                    self.segments.pop();
                }
                _ => break,
            }
        }
    }

    /// 截断画布顶部 `delta` 行并同步收缩末尾向上前置段历史。
    fn trim_top_rows(&mut self, delta: u32) {
        self.rows.remove_top(delta);
        self.history_sigs.remove_top(delta);
        self.content_rows = self.rows.height();
        let mut rem = delta;
        while rem > 0 {
            match self.segments.last_mut() {
                Some(segment) if segment.prepended && segment.rows > rem => {
                    segment.rows -= rem;
                    rem = 0;
                }
                Some(segment) if segment.prepended => {
                    rem -= segment.rows;
                    self.segments.pop();
                }
                _ => break,
            }
        }
    }

    /// 反向滚动命中早期位置后：截断底部 `delta` 行、同步撤销段历史并刷新参考帧。
    fn apply_reverse_crop(&mut self, delta: u32, frame: &[u8], ns: Signs, eff_top: u32, eff_bottom: u32, h: u32) {
        self.trim_bottom_rows(delta);
        self.update_footer(frame);
        self.prev = frame.to_vec();
        self.prev_sigs = ns;
        self.prev_eff_top = eff_top;
        self.prev_eff_bottom = eff_bottom;
        self.prev_to_canvas = i64::from(self.content_rows) - i64::from(h.saturating_sub(eff_bottom));
        self.prev_last_append = 0;
        self.prev_last_prepend = 0;
        self.still_run = 0;
        self.clamp_crops();
    }

    /// 已确认首屏固定区后的单步定位：先尝试排除相邻两帧动态粘滞顶/底带，
    /// 用真实位移差分核验动态带并拒绝极小尾步误检；同时复用静态列与移动通道增强定位。
    fn locate_with_dynamic_bands(&self, ns: &Signs, h: u32) -> (stitch::Match, u32, u32, u32, u32) {
        let params = self.params;
        let base_top = self.scan_fixed_top;
        let base_bottom = self.scan_fixed_bottom;
        let (dyn_top, dyn_bottom) =
            stitch::dynamic_fixed_regions(&self.prev_sigs, ns, h, base_top, base_bottom, &params);
        let loc_top = dyn_top.max(self.prev_eff_top);
        let loc_bottom = dyn_bottom.max(self.prev_eff_bottom);

        let verify_dyn = |dm: stitch::Match, dt: u32, db: u32| -> Option<(u32, u32)> {
            if !dm.confident || dm.offset.unsigned_abs() < MIN_DYNAMIC_BAR_SHIFT {
                return None;
            }
            let (vt, vb) =
                stitch::verify_fixed_bands_by_shift(&self.prev_sigs, ns, h, dt, db, dm.offset, params.min_fixed);
            let et = vt.max(base_top);
            let eb = vb.max(base_bottom);
            (et > base_top || eb > base_bottom).then_some((et, eb))
        };

        if dyn_top > base_top || dyn_bottom > base_bottom {
            if loc_top.saturating_add(loc_bottom).saturating_add(8) <= h {
                let dm = stitch::locate_smart(
                    &self.prev_sigs,
                    ns,
                    self.w,
                    h,
                    loc_top,
                    loc_bottom,
                    &self.masks,
                    self.last_scroll_dir,
                    &params,
                );
                if let Some((et, eb)) = verify_dyn(dm, dyn_top, dyn_bottom) {
                    return (dm, et, eb, et.max(self.prev_eff_top), eb.max(self.prev_eff_bottom));
                }
            }
            if (loc_top, loc_bottom) != (dyn_top, dyn_bottom) {
                let dm = stitch::locate_smart(
                    &self.prev_sigs,
                    ns,
                    self.w,
                    h,
                    dyn_top,
                    dyn_bottom,
                    &self.masks,
                    self.last_scroll_dir,
                    &params,
                );
                if let Some((et, eb)) = verify_dyn(dm, dyn_top, dyn_bottom) {
                    return (dm, et, eb, et, eb);
                }
            }
        }

        if (self.prev_eff_top > base_top || self.prev_eff_bottom > base_bottom)
            && loc_top.saturating_add(loc_bottom).saturating_add(8) <= h
        {
            let pm = stitch::locate_smart(
                &self.prev_sigs,
                ns,
                self.w,
                h,
                loc_top,
                loc_bottom,
                &self.masks,
                self.last_scroll_dir,
                &params,
            );
            if pm.confident && pm.offset != 0 {
                // 小步微滚（1..5px）未达动态带重核验门槛时，若原已锁定的动态顶/底带仍在边缘静止，
                // 必须沿用已确认高度，防止底栏在小步滚动时重新漏拼进画布；边界一旦消失（dyn 归回 base）立即释放。
                if pm.offset.unsigned_abs() < MIN_DYNAMIC_BAR_SHIFT {
                    let kept_top = dyn_top.min(self.prev_eff_top).max(base_top);
                    let kept_bot = dyn_bottom.min(self.prev_eff_bottom).max(base_bottom);
                    return (pm, kept_top, kept_bot, loc_top, loc_bottom);
                }
                return (pm, base_top, base_bottom, loc_top, loc_bottom);
            }
        }

        let m = stitch::locate_smart(
            &self.prev_sigs,
            ns,
            self.w,
            h,
            base_top,
            base_bottom,
            &self.masks,
            self.last_scroll_dir,
            &params,
        );
        (m, base_top, base_bottom, base_top, base_bottom)
    }

    fn push_inner(&mut self, frame: &[u8], h: u32) -> Step {
        let params = self.params;
        self.pushes = self.pushes.wrapping_add(1);
        let ns = Signs::new(frame, self.w, h);
        let (m, eff_top, eff_bottom, loc_top, loc_bottom) = if self.fixed_done {
            self.locate_with_dynamic_bands(&ns, h)
        } else {
            let m = self.locate_first(&ns, h);
            (
                m,
                self.scan_fixed_top,
                self.scan_fixed_bottom,
                self.scan_fixed_top,
                self.scan_fixed_bottom,
            )
        };
        // 调试：每拍的定位结果、分数分母（有信息量行）与画面变化占比。
        // 文本日志常开（每拍一行、几 KB、不含画面）；`chg` 同时是
        // 「画面变了却判没动」与「过滚 vs 低纹理失败」的判据，所以总得算。
        let chg = self.prev_sigs.changed_ratio(&ns, h);
        super::debug::log(&format!(
            "push: offset={} start={} end={} confident={} fixed_top={} fixed_bottom={} info={} changed={:.0}%",
            m.offset,
            m.start,
            m.end,
            m.confident,
            eff_top,
            eff_bottom,
            self.prev_sigs.info_rows(h),
            chg * 100.0
        ));
        // 每 25 拍的抽样落盘成本高（全屏 PNG 编码几十 ms/张），只在开发者的
        // `LOUPE_DEBUG` 下做；异常帧落盘不受影响。
        if super::debug::verbose() && self.pushes.is_multiple_of(25) {
            super::debug::dump_pair("seq", &self.prev, frame, self.w, h);
        }
        // 画面明显变了却判「没动」：把两帧落盘，区分「页面真没滚」与「抓到的是旧帧」。
        if m.confident && m.offset == 0 && chg > 0.5 {
            super::debug::log("still-but-changed: 画面在变但判无位移");
            super::debug::dump_pair("still", &self.prev, frame, self.w, h);
        }

        // 反向滚动自动裁剪：定位失败或检测到向上位移时，回溯底部历史寻找更早匹配位置。
        if self.auto_crop && (!m.confident || m.offset < 0) {
            let max_back = h.saturating_mul(REVERSE_SEARCH_MULT);
            let rev = self
                .history_sigs
                .locate_reverse(&ns, h, eff_top, eff_bottom, max_back, MIN_CROP_STEP, &params)
                .map(|delta| (delta, eff_top, eff_bottom))
                .or_else(|| {
                    if (eff_top, eff_bottom) != (self.scan_fixed_top, self.scan_fixed_bottom) {
                        self.history_sigs
                            .locate_reverse(
                                &ns,
                                h,
                                self.scan_fixed_top,
                                self.scan_fixed_bottom,
                                max_back,
                                MIN_CROP_STEP,
                                &params,
                            )
                            .map(|delta| (delta, self.scan_fixed_top, self.scan_fixed_bottom))
                    } else {
                        None
                    }
                });
            if let Some((delta, rev_top, rev_bottom)) = rev {
                self.apply_reverse_crop(delta, frame, ns, rev_top, rev_bottom, h);
                self.last_fail = None;
                super::debug::log(&format!("cropped: delta={delta} total={}", self.height()));
                return Step::Cropped { rows: delta };
            }
            // 已向下拼接过且本次已可信定位到向上位移：
            // 1. 极微小回抖 (< MIN_CROP_STEP) 当静止忽略；
            // 2. 回滚量未超出已向下追加的行数（例如回滚时出现悬浮回底按钮导致历史比对略低于高门槛），
            //    直接按已确认位移裁去底部，避免卡死在失败态；
            // 3. 回滚量超出已向下追加行数（用户一路回滚并越过起始位置），先裁掉底部已下滚段，
            //    再把越过起点的那段内容前置到画布顶部，保持连续无重复。
            if m.confident && m.offset < 0 && self.has_down_segments() {
                let shift = m.offset.unsigned_abs();
                if shift < MIN_CROP_STEP {
                    self.still_run += 1;
                    self.last_fail = None;
                    return Step::Still;
                }
                let content_h = h.saturating_sub(eff_top + eff_bottom);
                let removable = self.trailing_down_rows(content_h);
                let prev_bottom = self.prev_to_canvas + i64::from(h.saturating_sub(self.prev_eff_bottom));
                let ahead_b = (i64::from(self.content_rows) - prev_bottom).max(0) as u32;
                let target_trim = shift.saturating_add(ahead_b);
                if target_trim <= removable {
                    self.apply_reverse_crop(target_trim, frame, ns, eff_top, eff_bottom, h);
                    self.last_fail = None;
                    super::debug::log(&format!("cropped(direct): delta={target_trim} total={}", self.height()));
                    return Step::Cropped { rows: target_trim };
                }
                let extra = (-(self.prev_to_canvas + i64::from(m.offset)) - i64::from(eff_top)).max(0) as u32;
                if extra == 0 {
                    self.apply_reverse_crop(removable, frame, ns, eff_top, eff_bottom, h);
                    self.last_fail = None;
                    return Step::Cropped { rows: removable };
                }
                if self.content_rows.saturating_sub(removable) + extra > self.max_height {
                    self.prev = frame.to_vec();
                    self.prev_sigs = ns;
                    self.last_fail = None;
                    return Step::Limit;
                }
                if removable > 0 {
                    self.trim_bottom_rows(removable);
                }
                let start = eff_top;
                let end = (start + extra).min(h.saturating_sub(eff_bottom));
                let prepended = end.saturating_sub(start);
                self.rows.prepend_masked(frame, start, end, &self.masks);
                self.history_sigs.prepend_from(&ns, start, end);
                self.content_rows = self.rows.height();
                self.segments.push(Segment {
                    prepended: true,
                    rows: prepended,
                    prior_footer: None,
                });
                self.prev = frame.to_vec();
                self.prev_sigs = ns;
                self.prev_eff_top = eff_top;
                self.prev_eff_bottom = eff_bottom;
                self.prev_to_canvas = -i64::from(eff_top);
                self.prev_last_append = 0;
                self.prev_last_prepend = prepended;
                self.still_run = 0;
                self.last_fail = None;
                self.clamp_crops();
                super::debug::log(&format!(
                    "cropped+prepended: trimmed={removable} prepended={prepended} total={}",
                    self.height()
                ));
                return Step::Appended {
                    offset: -(prepended as i32),
                    rows: prepended,
                };
            }
        }

        if !m.confident {
            super::debug::dump_pair("failed", &self.prev, frame, self.w, h);
        }
        // 不确定：保持 prev 不变（它必须始终是「最后一次成功拼入的帧」），
        // 用户向回滚入重叠区或动画稳定后即可无缝恢复。
        if !m.confident {
            let has_texture = self.prev_sigs.info_rows(h) >= 6 && ns.info_rows(h) >= 6;
            self.last_fail = Some(if chg >= 0.12 && has_texture {
                FailKind::Overshoot
            } else {
                FailKind::LowTexture
            });
            return Step::Failed;
        }
        self.last_fail = None;
        // 无位移：同样不更新 prev，避免动画把参考帧一点点带偏。
        if m.offset == 0 {
            self.still_run += 1;
            return Step::Still;
        }
        self.still_run = 0;

        let prepend = m.offset < 0;
        if !prepend {
            // 若本拍新检测出动态底栏且上一拍刚把对应底部行拼入画布末尾，先剔除那段瞬时底栏像素。
            let mut trim_stale_bottom = 0u32;
            if eff_bottom > self.prev_eff_bottom && self.prev_last_append > 0 {
                let c = i64::from(self.content_rows);
                let bar_start = self.prev_to_canvas + i64::from(h.saturating_sub(eff_bottom));
                let bar_end = self.prev_to_canvas + i64::from(h.saturating_sub(self.prev_eff_bottom));
                if bar_end == c && bar_start < c {
                    let committed_start = c - i64::from(self.prev_last_append);
                    let trim_start = bar_start.max(committed_start).max(0);
                    trim_stale_bottom = ((c - trim_start).max(0) as u32).min(self.content_rows.saturating_sub(1));
                }
            }
            let c_after_trim = self.content_rows - trim_stale_bottom;
            let new_to_canvas = self.prev_to_canvas + i64::from(m.offset);
            let splice_end = h.saturating_sub(eff_bottom);
            let splice_start =
                (i64::from(c_after_trim) - new_to_canvas).clamp(i64::from(eff_top), i64::from(splice_end)) as u32;
            let rows = splice_end.saturating_sub(splice_start);
            if c_after_trim + rows > self.max_height {
                self.prev = frame.to_vec();
                self.prev_sigs = ns;
                return Step::Limit;
            }
            if trim_stale_bottom > 0 {
                self.trim_bottom_rows(trim_stale_bottom);
            }
            if rows == 0 {
                self.prev = frame.to_vec();
                self.prev_sigs = ns;
                self.prev_to_canvas = new_to_canvas;
                self.prev_eff_top = eff_top;
                self.prev_eff_bottom = eff_bottom;
                self.prev_last_append = 0;
                self.prev_last_prepend = 0;
                if trim_stale_bottom > 0 {
                    self.clamp_crops();
                }
                return Step::Still;
            }
            self.maybe_update_static_masks(frame, h, loc_top, loc_bottom, m.offset);
            let prior_footer = (self.scan_fixed_bottom != 0).then(|| Arc::clone(&self.footer));
            let append_canvas_start = self.rows.height();
            self.rows.append_masked(frame, splice_start, splice_end, &self.masks);
            self.history_sigs.append_from(&ns, splice_start, splice_end);
            self.update_footer(frame);
            self.content_rows = self.rows.height();
            self.update_static_and_heal(
                frame,
                h,
                m.offset,
                new_to_canvas,
                eff_top,
                eff_bottom,
                append_canvas_start,
                splice_start,
                rows,
            );
            self.segments.push(Segment {
                prepended: false,
                rows,
                prior_footer,
            });
            self.prev = frame.to_vec();
            self.prev_sigs = ns;
            self.prev_to_canvas = new_to_canvas;
            self.prev_eff_top = eff_top;
            self.prev_eff_bottom = eff_bottom;
            self.prev_last_append = rows;
            self.prev_last_prepend = 0;
            self.last_scroll_dir = 1;
            if trim_stale_bottom > 0 {
                self.clamp_crops();
            }
            return Step::Appended { offset: m.offset, rows };
        }

        // 向上滚动前置路径：若新检测到动态顶栏且上一拍刚把对应顶部行前置到画布开头，先剔除那段瞬时顶栏。
        let mut trim_stale_top = 0u32;
        if eff_top > self.prev_eff_top && self.prev_last_prepend > 0 {
            let bar_start = self.prev_to_canvas + i64::from(self.prev_eff_top);
            let bar_end = self.prev_to_canvas + i64::from(eff_top);
            if bar_start == 0 && bar_end > 0 {
                trim_stale_top = (bar_end.min(i64::from(self.prev_last_prepend)).max(0) as u32)
                    .min(self.content_rows.saturating_sub(1));
            }
        }
        let c_after_trim = self.content_rows - trim_stale_top;
        let prev_after_trim = self.prev_to_canvas - i64::from(trim_stale_top);
        let new_to_canvas_pre = prev_after_trim + i64::from(m.offset);
        let max_end = h.saturating_sub(eff_bottom);
        let splice_start = eff_top;
        // 仅当新视口内容真正越出画布顶部（行号 < 0）时才前置，关闭自动裁剪时在已拼画布内回看绝不重复前置。
        let splice_end = if new_to_canvas_pre + i64::from(eff_top) < 0 {
            (-new_to_canvas_pre).clamp(i64::from(eff_top), i64::from(max_end)) as u32
        } else {
            eff_top
        };
        let rows = splice_end.saturating_sub(splice_start);
        if c_after_trim + rows > self.max_height {
            self.prev = frame.to_vec();
            self.prev_sigs = ns;
            return Step::Limit;
        }
        if trim_stale_top > 0 {
            self.trim_top_rows(trim_stale_top);
        }
        if rows == 0 {
            self.prev = frame.to_vec();
            self.prev_sigs = ns;
            self.prev_to_canvas = new_to_canvas_pre;
            self.prev_eff_top = eff_top;
            self.prev_eff_bottom = eff_bottom;
            self.prev_last_append = 0;
            self.prev_last_prepend = 0;
            if trim_stale_top > 0 {
                self.clamp_crops();
            }
            return Step::Still;
        }
        self.maybe_update_static_masks(frame, h, loc_top, loc_bottom, m.offset);
        self.rows.prepend_masked(frame, splice_start, splice_end, &self.masks);
        self.history_sigs.prepend_from(&ns, splice_start, splice_end);
        self.content_rows = self.rows.height();
        let new_to_canvas_pre_final = -i64::from(eff_top);
        self.update_static_and_heal(
            frame,
            h,
            m.offset,
            new_to_canvas_pre_final,
            eff_top,
            eff_bottom,
            0,
            splice_start,
            rows,
        );
        self.segments.push(Segment {
            prepended: true,
            rows,
            prior_footer: None,
        });
        self.prev = frame.to_vec();
        self.prev_sigs = ns;
        self.prev_to_canvas = new_to_canvas_pre_final;
        self.prev_eff_top = eff_top;
        self.prev_eff_bottom = eff_bottom;
        self.prev_last_append = 0;
        self.prev_last_prepend = rows;
        self.last_scroll_dir = -1;
        if trim_stale_top > 0 {
            self.clamp_crops();
        }
        Step::Appended { offset: m.offset, rows }
    }

    /// 更新二维静止/悬浮元素掩码，记录新写入行的遮挡块，并对已滚出遮挡区的画布块做无遮挡原像素修复。
    #[allow(clippy::too_many_arguments)]
    fn update_static_and_heal(
        &mut self,
        frame: &[u8],
        h: u32,
        offset: i32,
        new_to_canvas: i64,
        eff_top: u32,
        eff_bottom: u32,
        written_canvas_start: u32,
        written_frame_start: u32,
        written_rows: u32,
    ) {
        let has_static = self
            .static_mask
            .update(&self.prev, frame, self.w, h, offset, eff_top, eff_bottom);
        let had_pending_occlusion = self.rows.has_any_occlusion();
        if !has_static && !had_pending_occlusion {
            return;
        }
        let vis_top = eff_top.min(h);
        let vis_bot = h.saturating_sub(eff_bottom).max(vis_top);
        let vis_c0 = (new_to_canvas + i64::from(vis_top)).clamp(0, i64::from(self.content_rows)) as u32;
        let vis_c1 = (new_to_canvas + i64::from(vis_bot)).clamp(0, i64::from(self.content_rows)) as u32;

        if has_static {
            // 1) 为本拍刚写入画布的行打上静止/悬浮遮挡位图
            for i in 0..written_rows {
                let cy = written_canvas_start + i;
                let vy = written_frame_start + i;
                let bits = self.static_mask.row_occluded_bits(vy);
                self.rows.set_row_occluded(cy, bits);
            }

            // 2) 对本拍首次确认的新静止块，按列合并区间回溯标记前 1~2 拍留下的残留鬼影块
            let newly: Vec<(usize, usize)> = self.static_mask.newly_masked().to_vec();
            if !newly.is_empty() {
                let lookback = offset.unsigned_abs().saturating_add(48);
                let gw = self.static_mask.grid_width();
                let mut col_ranges: Vec<Option<(u32, u32)>> = vec![None; gw];
                for (tx, ty) in newly {
                    if tx >= gw {
                        continue;
                    }
                    let y0 = (ty as u32).saturating_mul(STATIC_TILE).max(vis_top);
                    let y1 = ((ty as u32) + 1).saturating_mul(STATIC_TILE).min(vis_bot);
                    if y1 <= y0 {
                        continue;
                    }
                    col_ranges[tx] = Some(match col_ranges[tx] {
                        None => (y0, y1),
                        Some((a, b)) => (a.min(y0), b.max(y1)),
                    });
                }
                for (tx, span) in col_ranges.into_iter().enumerate() {
                    let Some((tile_y0, tile_y1)) = span else {
                        continue;
                    };
                    let scan_vy0 = if offset > 0 {
                        tile_y0.saturating_sub(lookback).max(vis_top)
                    } else {
                        tile_y0
                    };
                    let scan_vy1 = if offset > 0 {
                        tile_y1
                    } else {
                        tile_y1.saturating_add(lookback).min(vis_bot)
                    };
                    let sample_step = ((tile_y1 - tile_y0) / 8).max(2);
                    for vy in scan_vy0..scan_vy1 {
                        let cy_i = new_to_canvas + i64::from(vy);
                        if cy_i < 0 || cy_i >= i64::from(self.content_rows) {
                            continue;
                        }
                        let cy = cy_i as u32;
                        if self.static_mask.is_masked_at_row(tx, vy) {
                            self.rows.mark_tile_occluded(cy, tx);
                        } else {
                            let canvas_row = self.rows.row(cy);
                            if !StaticMask::row_tile_matches_static(canvas_row, frame, self.w, vy, tx) {
                                let hit_static = (tile_y0..tile_y1)
                                    .step_by(sample_step as usize)
                                    .any(|sy| StaticMask::row_tile_matches_static(canvas_row, frame, self.w, sy, tx));
                                if hit_static {
                                    self.rows.mark_tile_occluded(cy, tx);
                                }
                            }
                        }
                    }
                }
            }
        }

        // 3) 像素级修复：凡已滚出静止掩码、当前位于无遮挡视口位置的画布块，用新帧原像素无损替换
        let stride = self.w as usize * 4;
        let gw = self.static_mask.grid_width();
        let mut heal_cols: Vec<usize> = Vec::new();
        for cy in vis_c0..vis_c1 {
            if !self.rows.row_has_occlusion(cy) {
                continue;
            }
            let vy = (i64::from(cy) - new_to_canvas) as u32;
            let frame_off = vy as usize * stride;
            if frame_off + stride > frame.len() {
                continue;
            }
            heal_cols.clear();
            for (wi, &word) in self.rows.row_occluded(cy).iter().enumerate() {
                let mut bits = word;
                while bits != 0 {
                    let tz = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let tx = wi * 64 + tz;
                    if tx < gw
                        && !self.static_mask.is_masked_at_row(tx, vy)
                        && !tile_overlaps_col_masks(tx, self.w, &self.masks)
                    {
                        heal_cols.push(tx);
                    }
                }
            }
            if heal_cols.is_empty() {
                continue;
            }
            let src_row = &frame[frame_off..frame_off + stride];
            {
                let dst_row = self.rows.row_mut(cy);
                for &tx in &heal_cols {
                    let x0 = tx * STATIC_TILE as usize;
                    let x1 = ((tx + 1) * STATIC_TILE as usize).min(self.w as usize);
                    if x1 > x0 {
                        let b0 = x0 * 4;
                        let b1 = x1 * 4;
                        dst_row[b0..b1].copy_from_slice(&src_row[b0..b1]);
                    }
                }
            }
            for &tx in &heal_cols {
                self.rows.clear_tile_occluded(cy, tx);
            }
            self.history_sigs.update_row(cy, self.rows.row(cy), self.w);
        }
    }

    /// 粘滞侧栏（论坛的话题侧栏、时间轴、聊天窗左右栏）：
    /// - 支持连续微滚累积至 `MIN_MASK_SHIFT` 后触发检测；
    /// - 每次达门槛都复核既有静态列，若后续出现全宽图片/正文随滚动位移移动，立即释放该列掩码避免永久抹平；
    /// - 前 3 次大步长滚动逐拍初检，之后按周期复检以捕获滚过首屏后才固定的侧栏与滚动条。
    fn maybe_update_static_masks(&mut self, frame: &[u8], h: u32, top: u32, bottom: u32, offset: i32) {
        if offset == 0 {
            return;
        }
        let expected_len = self.w as usize * h as usize * 4;
        if self.prev.len() < expected_len || frame.len() < expected_len {
            return;
        }
        let owned_ref;
        let (cmp_prev, eff_offset): (&[u8], i32) =
            if offset.unsigned_abs() < MIN_MASK_SHIFT || self.mask_probe_accum != 0 {
                if self.mask_probe_frame.len() != expected_len
                    || (self.mask_probe_accum != 0 && self.mask_probe_accum.signum() != offset.signum())
                {
                    self.mask_probe_frame = self.prev[..expected_len].to_vec();
                    self.mask_probe_accum = 0;
                }
                self.mask_probe_accum = self.mask_probe_accum.saturating_add(offset);
                if self.mask_probe_accum.unsigned_abs() < MIN_MASK_SHIFT {
                    return;
                }
                owned_ref = std::mem::take(&mut self.mask_probe_frame);
                let total_off = std::mem::replace(&mut self.mask_probe_accum, 0);
                (&owned_ref, total_off)
            } else {
                (&self.prev[..expected_len], offset)
            };

        // 先复核已有静态列：一旦后续滚出侧栏换为全宽滚动正文，立即释放避免永久擦除正文。
        if !self.masks.is_empty() {
            let w = self.w;
            self.masks.retain(|&(a, b, _)| {
                stitch::is_static_column_still_static(cmp_prev, frame, w, h, top, bottom, eff_offset, a, b)
            });
        }

        self.mask_large_steps = self.mask_large_steps.saturating_add(1);
        let should_check = if self.masks.is_empty() {
            self.mask_large_steps <= 3 || self.mask_large_steps.is_multiple_of(LATE_MASK_CHECK_INTERVAL)
        } else {
            self.mask_large_steps.is_multiple_of(LATE_MASK_CHECK_INTERVAL * 2)
        };
        if should_check {
            let found = stitch::static_columns(cmp_prev, frame, self.w, h, top, bottom, eff_offset);
            if self.masks.is_empty() {
                self.masks = found;
            } else if !found.is_empty() {
                merge_static_masks(&mut self.masks, found, self.w);
            }
        }
    }

    /// 是否有可撤销的段。
    pub fn can_undo(&self) -> bool {
        !self.segments.is_empty()
    }

    /// 撤销最后一段内容（失败修正入口）。
    pub fn undo_last(&mut self) -> bool {
        let Some(segment) = self.segments.pop() else {
            return false;
        };
        if segment.prepended {
            self.rows.remove_top(segment.rows);
            self.history_sigs.remove_top(segment.rows);
        } else {
            self.rows.remove_bottom(segment.rows);
            self.history_sigs.remove_bottom(segment.rows);
            if let Some(footer) = segment.prior_footer {
                self.footer = footer;
            }
        }
        self.content_rows = self.rows.height();
        // 同步参考帧签名到撤销后的画布边界，确保撤销后继续滚动能无缝衔接。
        let content_h = self
            .prev_sigs
            .len()
            .saturating_sub(self.scan_fixed_top + self.scan_fixed_bottom);
        if content_h > 0 {
            let boundary = if segment.prepended {
                self.history_sigs.head_copy(content_h)
            } else {
                self.history_sigs.tail_copy(content_h)
            };
            if let Some(sigs) = boundary {
                self.prev_sigs.replace_content(self.scan_fixed_top, &sigs);
            }
        }
        self.prev_eff_top = self.scan_fixed_top;
        self.prev_eff_bottom = self.scan_fixed_bottom;
        self.prev_last_append = 0;
        self.prev_last_prepend = 0;
        self.prev_to_canvas = if segment.prepended {
            -i64::from(self.scan_fixed_top)
        } else {
            i64::from(self.content_rows) - i64::from(self.prev_sigs.len().saturating_sub(self.scan_fixed_bottom))
        };
        self.last_fail = None;
        self.clamp_crops();
        true
    }

    /// 取整图第 `y` 行（含页眉与页脚）。
    fn row_at(&self, y: u32) -> Option<&[u8]> {
        let stride = self.w as usize * 4;
        if y < self.header_h {
            let o = y as usize * stride;
            return self.header.get(o..o + stride);
        }
        let y = y - self.header_h;
        if y < self.content_rows {
            return Some(self.rows.row(y));
        }
        let y = y - self.content_rows;
        if y < self.footer_h {
            let o = y as usize * stride;
            return self.footer.get(o..o + stride);
        }
        None
    }

    /// 按需拷贝整图 `[start_row .. start_row + row_count)` 的全分辨率 RGBA 像素带，
    /// 跨页眉、内容行缓冲与页脚无缝衔接且自动钳位到画布总高，避免整张长图拷贝。
    /// 返回 `(宽, 实际拷贝行数, RGBA 字节)`；越界或空范围返回 `None`。
    pub fn copy_row_band(&self, start_row: u32, row_count: u32) -> Option<(u32, u32, Vec<u8>)> {
        let total = self.height();
        if self.w == 0 || total == 0 || row_count == 0 || start_row >= total {
            return None;
        }
        let end_row = start_row.saturating_add(row_count).min(total);
        let copied_rows = end_row.saturating_sub(start_row);
        if copied_rows == 0 {
            return None;
        }
        let stride = (self.w as usize).checked_mul(4)?;
        let total_bytes = stride.checked_mul(copied_rows as usize)?;
        let mut out = Vec::with_capacity(total_bytes);

        let hdr_end = self.header_h;
        let content_end = hdr_end.saturating_add(self.content_rows);

        // 1. 页眉段 [0 .. hdr_end)
        let h0 = start_row.min(hdr_end);
        let h1 = end_row.min(hdr_end);
        if h1 > h0 {
            let b0 = (h0 as usize).checked_mul(stride)?;
            let b1 = (h1 as usize).checked_mul(stride)?;
            out.extend_from_slice(self.header.get(b0..b1)?);
        }

        // 2. 正文行缓冲段 [hdr_end .. content_end)
        let c0 = start_row.max(hdr_end).min(content_end);
        let c1 = end_row.max(hdr_end).min(content_end);
        if c1 > c0 {
            let row_start = c0 - hdr_end;
            let row_end = c1 - hdr_end;
            if row_end > self.rows.height() {
                return None;
            }
            for y in row_start..row_end {
                let row = self.rows.row(y);
                out.extend_from_slice(row.get(..stride)?);
            }
        }

        // 3. 页脚段 [content_end .. total)
        let f0 = start_row.max(content_end).min(total);
        let f1 = end_row.max(content_end).min(total);
        if f1 > f0 {
            let b0 = ((f0 - content_end) as usize).checked_mul(stride)?;
            let b1 = ((f1 - content_end) as usize).checked_mul(stride)?;
            out.extend_from_slice(self.footer.get(b0..b1)?);
        }

        if out.len() != total_bytes {
            return None;
        }
        Some((self.w, copied_rows, out))
    }

    /// 生成整图缩略图（预览）：最近邻抽样，等比缩放到 `max_w × max_h` 内。
    /// 成本只与目标尺寸相关，与拼接图高度无关（不先合成整张大图）。
    pub fn thumbnail(&self, max_w: u32, max_h: u32) -> Option<tiny_skia::Pixmap> {
        let (sw, sh) = (self.w, self.height());
        if sw == 0 || sh == 0 || max_w == 0 || max_h == 0 {
            return None;
        }
        // 等比缩放：宽高都不超过上限
        let scale = (max_w as f32 / sw as f32).min(max_h as f32 / sh as f32);
        let tw = ((sw as f32 * scale) as u32).clamp(1, max_w);
        let th = ((sh as f32 * scale) as u32).clamp(1, max_h);
        let mut out = vec![0u8; (tw * th * 4) as usize];
        let dst_stride = tw as usize * 4;
        for y in 0..th {
            let sy = (y as u64 * sh as u64 / th as u64) as u32;
            let Some(row) = self.row_at(sy) else { continue };
            let dst = y as usize * dst_stride;
            for x in 0..tw {
                let sx = (x as u64 * sw as u64 / tw as u64) as usize * 4;
                let d = dst + x as usize * 4;
                if let Some(px) = row.get(sx..sx + 4) {
                    out[d..d + 4].copy_from_slice(px);
                }
            }
        }
        tiny_skia::Pixmap::from_vec(out, tiny_skia::IntSize::from_wh(tw, th)?)
    }

    /// 导出画布像素（页眉 + 内容 + 页脚，并应用手动上下裁剪边距）。
    pub fn to_pixmap(&self) -> Option<tiny_skia::Pixmap> {
        let total = self.height();
        if self.w == 0 || total == 0 {
            return None;
        }
        let (top, bottom) = self.effective_crops();
        let out_h = total.saturating_sub(top + bottom);
        if out_h == 0 {
            return None;
        }
        let stride = self.w as usize * 4;
        let mut data = Vec::with_capacity(stride * out_h as usize);
        for y in top..(total - bottom) {
            let row = self.row_at(y)?;
            data.extend_from_slice(row);
        }
        tiny_skia::Pixmap::from_vec(data, tiny_skia::IntSize::from_wh(self.w, out_h)?)
    }

    /// 导出画布像素；若仅采集了首帧（尚未收到第二帧便立刻完成）则直接导出首帧，避免空画布失败。
    pub fn to_pixmap_or_seed(&self) -> Option<tiny_skia::Pixmap> {
        if self.height() > 0 {
            return self.to_pixmap();
        }
        let first = self.first.as_ref()?;
        let stride = (self.w as usize).checked_mul(4)?;
        if stride == 0 || first.is_empty() || !first.len().is_multiple_of(stride) {
            return None;
        }
        let h = u32::try_from(first.len() / stride).ok()?;
        tiny_skia::Pixmap::from_vec(first.clone(), tiny_skia::IntSize::from_wh(self.w, h)?)
    }
}

/// 检查块列 `tx` 是否与全高粘滞侧栏掩码重叠（避免二维修复撤销侧栏抹平）。
fn tile_overlaps_col_masks(tx: usize, w: u32, masks: &[(u32, u32, [u8; 4])]) -> bool {
    if masks.is_empty() {
        return false;
    }
    let x0 = (tx as u32).saturating_mul(STATIC_TILE);
    let x1 = x0.saturating_add(STATIC_TILE).min(w);
    masks.iter().any(|&(a, b, _)| x0 < b && x1 > a)
}

/// 把复检新发现的非重叠静态列区间合入既有列表，总遮挡宽度超过视口 60% 时放弃合入。
fn merge_static_masks(existing: &mut Vec<(u32, u32, [u8; 4])>, extra: Vec<(u32, u32, [u8; 4])>, w: u32) {
    let mut masked: u32 = existing.iter().map(|(a, b, _)| b.saturating_sub(*a)).sum();
    for item in extra {
        let (a, b, _) = item;
        if b <= a {
            continue;
        }
        let overlaps = existing.iter().any(|&(ea, eb, _)| a < eb && b > ea);
        if overlaps {
            continue;
        }
        let next_masked = masked.saturating_add(b - a);
        if next_masked.saturating_mul(5) > w.saturating_mul(3) {
            continue;
        }
        existing.push(item);
        masked = next_masked;
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod band_tests {
    use super::*;

    fn row_pattern(w: u32, tag: u8, y: u32) -> Vec<u8> {
        let mut row = Vec::with_capacity(w as usize * 4);
        for x in 0..w {
            row.extend_from_slice(&[tag, (y & 0xff) as u8, (x & 0xff) as u8, 255]);
        }
        row
    }

    fn make_canvas_with_regions(w: u32, hdr: u32, content: u32, ftr: u32) -> Canvas {
        let mut c = Canvas::new(w, Params::default(), 30_000);
        let mut header = Vec::with_capacity((hdr * w * 4) as usize);
        for y in 0..hdr {
            header.extend_from_slice(&row_pattern(w, 10, y));
        }
        let mut body = Vec::with_capacity((content * w * 4) as usize);
        for y in 0..content {
            body.extend_from_slice(&row_pattern(w, 20, y));
        }
        let mut footer = Vec::with_capacity((ftr * w * 4) as usize);
        for y in 0..ftr {
            footer.extend_from_slice(&row_pattern(w, 30, y));
        }
        c.header = header;
        c.header_h = hdr;
        c.rows.append(&body, 0, content);
        c.content_rows = c.rows.height();
        c.footer = Arc::from(footer);
        c.footer_h = ftr;
        c
    }

    #[test]
    fn copy_row_band_spans_header_rows_and_footer_seamlessly() {
        let w = 12;
        let c = make_canvas_with_regions(w, 6, 10, 5);
        assert_eq!(c.height(), 21);
        let full = c.to_pixmap().expect("整图应可导出");
        let stride = w as usize * 4;

        // 跨越页眉 -> 正文 -> 页脚完整区间
        let (bw, bh, data) = c.copy_row_band(3, 16).expect("跨三区条带");
        assert_eq!((bw, bh), (w, 16));
        assert_eq!(data, &full.data()[3 * stride..19 * stride]);

        // 仅页眉与正文交界
        let (bw, bh, data) = c.copy_row_band(4, 5).expect("页眉正文交界");
        assert_eq!((bw, bh), (w, 5));
        assert_eq!(data, &full.data()[4 * stride..9 * stride]);

        // 正文与页脚交界且末尾超界钳位
        let (bw, bh, data) = c.copy_row_band(14, 100).expect("尾部钳位");
        assert_eq!((bw, bh), (w, 7));
        assert_eq!(data, &full.data()[14 * stride..21 * stride]);

        // 完整读取
        let (bw, bh, data) = c.copy_row_band(0, 50).expect("整图钳位");
        assert_eq!((bw, bh), (w, 21));
        assert_eq!(data, full.data());
    }

    #[test]
    fn copy_row_band_rejects_empty_and_out_of_bounds() {
        let empty = Canvas::new(16, Params::default(), 30_000);
        assert!(empty.copy_row_band(0, 10).is_none());

        let c = make_canvas_with_regions(8, 2, 4, 2);
        assert!(c.copy_row_band(0, 0).is_none());
        assert!(c.copy_row_band(8, 4).is_none());
        assert!(c.copy_row_band(999, 10).is_none());
        // 溢出保护：start_row + row_count 饱和到 total
        let (bw, bh, data) = c.copy_row_band(6, u32::MAX).expect("饱和钳位");
        assert_eq!((bw, bh), (8, 2));
        assert_eq!(data.len(), (8 * 2 * 4) as usize);
    }
}
