// SPDX-License-Identifier: GPL-3.0-only
//! 条带拼接：用每行 16 段（32 子桶）感知特征在两帧间匹配，求纵向像素偏移，
//! 定位重叠区并去除重复。纯函数、无窗口依赖，便于单测覆盖多种滚动场景。
//!
//! 术语：`offset` > 0 = 内容上移（向下滚动）；< 0 = 内容下移（向上滚动）。
//! 固定页眉/页脚与静态列检测见 `static_detect`，移动通道与高通渐变回退见 `fallback`。

mod fallback;
mod gradient;
mod static_detect;

pub use static_detect::{
    dynamic_fixed_regions, fixed_regions, is_static_column_still_static, static_columns, verify_fixed_bands_by_shift,
};

use std::collections::VecDeque;

/// 每行切成的分段数（16 段 × 2 子桶 = 32 桶，比旧 8 段水平分辨率翻倍）。
pub(super) const SEGS: usize = 16;
/// 每段切成的均值子桶数（整行共 32 桶，与旧版桶宽一致，保持 ClearType 免疫）。
pub(super) const SUBS: usize = 2;
/// 整行子桶总数。
pub(super) const BUCKETS: usize = SEGS * SUBS;
/// 判定单段内存在真实内容（非纯色留白）的最小通道极差。
const ACTIVE_RANGE: u8 = 8;
/// 子桶 G 通道容差（容忍 ClearType / 微小抗锯齿与色调映射抖动）。
const TOL_G: u8 = 2;
/// 子桶 R+B 通道和容差（ClearType 使 R/B 反向偏移，其和基本守恒）。
const TOL_RB_SUM: u16 = 4;
/// 子桶 R 通道宽容差（区分红蓝等色相变化，同时放过 ClearType 单侧彩边）。
const TOL_R: u8 = 18;
/// 候选位移至少要有这么多「有信息量行」参与计分，否则不可信。
pub(super) const MIN_INFO_ROWS: u32 = 6;
/// 拉普拉斯平滑先验行数：让高置信度的大重叠稳定压过偶然命中的极小重叠。
pub(super) const RANK_PRIOR: f32 = 16.0;
/// 远处候选位移的平手容差（平手时取更小位移，避免周期性内容跳大位移）。
pub(super) const TIE_EPS: f32 = 0.015;
/// 邻域精调半径（像素）：在胜出位移附近用截断 L1 消除 1~4px 抖动偏移。
pub(super) const REFINE_RADIUS: u32 = 4;
/// 截断 L1 每段误差上限，避免局部动画把整行 L1 拉爆。
pub(super) const SEG_L1_CAP: u32 = 24;
/// 反向滚动自动裁剪的最低置信度（删除已拼接内容，门槛略高于前向拼接）。
const REVERSE_MIN_RATIO: f32 = 0.72;

/// 子桶均值特征（ClearType 下 G 与 R+B 守恒）。
#[derive(Clone, Copy)]
pub(super) struct Bucket {
    pub(super) g: u8,
    pub(super) r: u8,
    pub(super) rb_sum: u16,
}

/// 行签名：32 子桶均值 + 16 段活动掩码 + 是否「有信息量」。
#[derive(Clone, Copy)]
pub(super) struct RowSig {
    pub(super) buckets: [Bucket; BUCKETS],
    /// 位 `k` 为 1 表示第 `k` 段内有像素变化（文字/图像/边框），为 0 表示纯色留白。
    pub(super) active: u16,
    /// 与上一条有信息量行明显不同才计分（空白/纯色/缓渐变不灌水）。
    pub(super) info: bool,
}

/// 计算单行签名（供 `Signs`、画布修复同步及 `engine::resync` 共用）。
pub(super) fn compute_row_sig(row: &[u8], w: u32) -> RowSig {
    let px = w as usize;
    let mut buckets = [Bucket { g: 0, r: 0, rb_sum: 0 }; BUCKETS];
    let mut active = 0u16;
    if px == 0 || row.len() < px * 4 {
        return RowSig {
            buckets,
            active: 0,
            info: false,
        };
    }
    for k in 0..SEGS {
        let sa = k * px / SEGS;
        let sb = (k + 1) * px / SEGS;
        let seg_len = sb.saturating_sub(sa);
        let mut min_r = 255u8;
        let mut min_g = 255u8;
        let mut min_b = 255u8;
        let mut max_r = 0u8;
        let mut max_g = 0u8;
        let mut max_b = 0u8;
        for j in 0..SUBS {
            let mut xa = sa + j * seg_len / SUBS;
            let mut xb = sa + (j + 1) * seg_len / SUBS;
            if xa >= px {
                xa = px - 1;
            }
            if xb <= xa {
                xb = (xa + 1).min(px);
            }
            let mut sr = 0u32;
            let mut sg = 0u32;
            let mut sb_sum = 0u32;
            let cnt = (xb - xa) as u32;
            for x in xa..xb {
                let o = x * 4;
                let r = row[o];
                let g = row[o + 1];
                let b = row[o + 2];
                sr += u32::from(r);
                sg += u32::from(g);
                sb_sum += u32::from(b);
                min_r = min_r.min(r);
                min_g = min_g.min(g);
                min_b = min_b.min(b);
                max_r = max_r.max(r);
                max_g = max_g.max(g);
                max_b = max_b.max(b);
            }
            buckets[k * SUBS + j] = Bucket {
                g: (sg / cnt) as u8,
                r: (sr / cnt) as u8,
                rb_sum: ((sr + sb_sum) / cnt) as u16,
            };
        }
        let range = (max_r - min_r).max(max_g - min_g).max(max_b - min_b);
        if range > ACTIVE_RANGE {
            active |= 1u16 << k;
        }
    }
    RowSig {
        buckets,
        active,
        info: true,
    }
}

/// 计算每行签名（长度 = 行数）。
fn row_sigs(frame: &[u8], w: u32, h: u32) -> Vec<RowSig> {
    let px = w as usize;
    let stride = px * 4;
    let mut out: Vec<RowSig> = Vec::with_capacity(h as usize);
    if px == 0 || h == 0 || frame.len() < stride * h as usize {
        return out;
    }
    let mut last_info: Option<RowSig> = None;
    for y in 0..h as usize {
        let mut sig = compute_row_sig(&frame[y * stride..(y + 1) * stride], w);
        sig.info = match &last_info {
            None => true,
            Some(prev) => row_distinct(prev, &sig),
        };
        if sig.info {
            last_info = Some(sig);
        }
        out.push(sig);
    }
    out
}

/// 两行是否足够不同（用于选出有信息量行，屏蔽纯色与极缓背景变化）。
#[inline]
pub(super) fn row_distinct(a: &RowSig, b: &RowSig) -> bool {
    if a.active != b.active {
        return true;
    }
    for j in 0..BUCKETS {
        let ba = a.buckets[j];
        let bb = b.buckets[j];
        if ba.g.abs_diff(bb.g) > 2 || ba.rb_sum.abs_diff(bb.rb_sum) > 3 || ba.r.abs_diff(bb.r) > 6 {
            return true;
        }
    }
    false
}

/// 单段是否一致（容忍 ClearType RGB 彩边与微小抗锯齿抖动）。
#[inline]
pub(super) fn seg_eq(a: &RowSig, b: &RowSig, k: usize) -> bool {
    let base = k * SUBS;
    for j in 0..SUBS {
        let ba = a.buckets[base + j];
        let bb = b.buckets[base + j];
        if ba.g.abs_diff(bb.g) > TOL_G || ba.rb_sum.abs_diff(bb.rb_sum) > TOL_RB_SUM || ba.r.abs_diff(bb.r) > TOL_R {
            return false;
        }
    }
    true
}

/// 两行是否「基本一致」：
/// 仅在含内容的活动段（`a.active | b.active`）上要求至少 `ceil(5/8)` 段匹配，
/// 同时要求两侧均平坦的背景段颜色一致；若整行全平坦则要求至少 3/4 段一致。
#[inline]
pub(super) fn sig_match(a: &RowSig, b: &RowSig) -> bool {
    let union = a.active | b.active;
    if union == 0 {
        let mut eq = 0usize;
        for k in 0..SEGS {
            if seg_eq(a, b, k) {
                eq += 1;
            }
        }
        return eq * 4 >= SEGS * 3;
    }
    let n_active = union.count_ones() as usize;
    let min_active = (n_active * 5).div_ceil(8);
    let mut eq_active = 0usize;
    for k in 0..SEGS {
        let bit = 1u16 << k;
        if union & bit != 0 {
            if seg_eq(a, b, k) {
                eq_active += 1;
            }
        } else if !seg_eq(a, b, k) {
            return false;
        }
    }
    eq_active >= min_active
}

/// 单行的截断分段 L1 误差：用于邻域精确对齐，单段上限防止局部动画干扰。
#[inline]
pub(super) fn row_l1(a: &RowSig, b: &RowSig) -> u32 {
    let mut total = 0u32;
    for k in 0..SEGS {
        let base = k * SUBS;
        let mut seg_err = 0u32;
        for j in 0..SUBS {
            let ba = a.buckets[base + j];
            let bb = b.buckets[base + j];
            seg_err += u32::from(ba.g.abs_diff(bb.g))
                + u32::from(ba.rb_sum.abs_diff(bb.rb_sum))
                + u32::from(ba.r.abs_diff(bb.r) / 4);
        }
        total += seg_err.min(SEG_L1_CAP);
    }
    total
}

/// 一帧的行签名。调用方可缓存上一帧的签名，每拍只算新帧。
#[derive(Default)]
pub struct Signs {
    sigs: Vec<RowSig>,
}

impl Signs {
    pub fn new(frame: &[u8], w: u32, h: u32) -> Self {
        Self {
            sigs: row_sigs(frame, w, h),
        }
    }

    pub fn len(&self) -> u32 {
        self.sigs.len() as u32
    }

    pub(super) fn as_slice(&self) -> &[RowSig] {
        &self.sigs
    }

    /// 用画布历史切片替换内容区签名（撤销后保持参考帧签名与画布边界同步）。
    pub(super) fn replace_content(&mut self, ct: u32, replacement: &[RowSig]) {
        let start = ct as usize;
        let end = start + replacement.len();
        if end <= self.sigs.len() {
            self.sigs[start..end].copy_from_slice(replacement);
        }
    }

    /// 诊断：与另一帧「同位置行不一致」的占比。
    pub fn changed_ratio(&self, other: &Signs, h: u32) -> f32 {
        let h = h as usize;
        if self.sigs.len() < h || other.sigs.len() < h || h == 0 {
            return 0.0;
        }
        let diff = (0..h).filter(|&i| !sig_match(&self.sigs[i], &other.sigs[i])).count();
        diff as f32 / h as f32
    }

    /// 诊断：有信息量行数（分数分母，太小说明页面几乎没内容）。
    pub fn info_rows(&self, h: u32) -> u32 {
        let h = (h as usize).min(self.sigs.len());
        self.sigs[..h].iter().filter(|s| s.info).count() as u32
    }
}

/// 画布历史行签名队列：与 `RowBuffer` 同步增删，供反向滚动自动裁剪检索早期垂直位置。
#[derive(Default)]
pub struct HistorySigs {
    sigs: VecDeque<RowSig>,
}

impl HistorySigs {
    pub fn new() -> Self {
        Self { sigs: VecDeque::new() }
    }

    pub fn len(&self) -> u32 {
        self.sigs.len() as u32
    }

    /// 更新指定画布行的签名（二维静止遮挡像素修复后同步刷新）。
    pub(super) fn update_row(&mut self, y: u32, row: &[u8], w: u32) {
        if let Some(slot) = self.sigs.get_mut(y as usize) {
            let mut sig = compute_row_sig(row, w);
            sig.info = slot.info;
            *slot = sig;
        }
    }

    /// 复制末尾 `n` 行签名（撤销向下段后回填参考帧用）。
    pub(super) fn tail_copy(&self, n: u32) -> Option<Vec<RowSig>> {
        let n = n as usize;
        if self.sigs.len() < n {
            return None;
        }
        let start = self.sigs.len() - n;
        Some(self.sigs.iter().skip(start).copied().collect())
    }

    /// 复制开头 `n` 行签名（撤销向上段后回填参考帧用）。
    pub(super) fn head_copy(&self, n: u32) -> Option<Vec<RowSig>> {
        let n = n as usize;
        if self.sigs.len() < n {
            return None;
        }
        Some(self.sigs.iter().take(n).copied().collect())
    }

    /// 把 `signs` 的 `[y0, y1)` 行签名追加到末尾。
    pub fn append_from(&mut self, signs: &Signs, y0: u32, y1: u32) {
        let a = (y0 as usize).min(signs.sigs.len());
        let b = (y1 as usize).min(signs.sigs.len());
        for sig in signs.sigs.get(a..b).into_iter().flatten() {
            self.sigs.push_back(*sig);
        }
    }

    /// 把 `signs` 的 `[y0, y1)` 行签名插入到开头（保持原始行序）。
    pub fn prepend_from(&mut self, signs: &Signs, y0: u32, y1: u32) {
        let a = (y0 as usize).min(signs.sigs.len());
        let b = (y1 as usize).min(signs.sigs.len());
        if let Some(slice) = signs.sigs.get(a..b) {
            for sig in slice.iter().rev() {
                self.sigs.push_front(*sig);
            }
        }
    }

    /// 删除开头 `n` 行签名。
    pub fn remove_top(&mut self, n: u32) {
        for _ in 0..n.min(self.len()) {
            self.sigs.pop_front();
        }
    }

    /// 删除末尾 `n` 行签名。
    pub fn remove_bottom(&mut self, n: u32) {
        for _ in 0..n.min(self.len()) {
            self.sigs.pop_back();
        }
    }

    /// 在画布近期已拼接历史中检索新帧是否回到了更早的垂直位置（反向滚动自动裁剪）。
    #[allow(clippy::too_many_arguments)]
    pub fn locate_reverse(
        &self,
        new: &Signs,
        h: u32,
        fixed_top: u32,
        fixed_bottom: u32,
        max_back: u32,
        min_step: u32,
        params: &Params,
    ) -> Option<u32> {
        let ct = fixed_top;
        let content_h = h.saturating_sub(fixed_top + fixed_bottom);
        let total_h = self.len();
        if content_h < 8 || min_step == 0 || new.sigs.len() < h as usize || total_h < content_h + min_step {
            return None;
        }
        let mut info_rows: Vec<u32> = Vec::with_capacity(content_h as usize);
        let mut last_kept: Option<&RowSig> = None;
        for i in 0..content_h {
            let sig = &new.sigs[(ct + i) as usize];
            let informative = match last_kept {
                None => true,
                Some(prev) => row_distinct(prev, sig),
            };
            if informative {
                info_rows.push(i);
                last_kept = Some(sig);
            }
        }
        let total = info_rows.len() as u32;
        if total < MIN_INFO_ROWS {
            return None;
        }

        let max_delta = max_back.min(total_h - content_h);
        if max_delta < min_step {
            return None;
        }
        let min_ratio = params.min_ratio.max(REVERSE_MIN_RATIO);
        let denom = total as f32;
        let mut best: Option<(f32, u32)> = None;
        let mut need = min_ratio;

        for delta in min_step..=max_delta {
            let canvas_y = (total_h - content_h - delta) as usize;
            let mut matched = 0u32;
            let mut seen = 0u32;
            let mut ok = true;
            for &i in &info_rows {
                seen += 1;
                if sig_match(&self.sigs[canvas_y + i as usize], &new.sigs[(ct + i) as usize]) {
                    matched += 1;
                } else if ((matched + (total - seen)) as f32) < need * denom {
                    ok = false;
                    break;
                }
            }
            if ok {
                let sc = matched as f32 / denom;
                let better = match best {
                    None => sc >= min_ratio,
                    Some((b, bd)) => {
                        if delta.abs_diff(bd) <= REFINE_RADIUS * 2 {
                            sc > b
                        } else {
                            sc > b + TIE_EPS
                        }
                    }
                };
                if better {
                    best = Some((sc, delta));
                    need = (sc - TIE_EPS).max(min_ratio);
                }
            }
        }
        let (_, best_delta) = best?;
        let lo = best_delta.saturating_sub(REFINE_RADIUS).max(min_step);
        let hi = best_delta.saturating_add(REFINE_RADIUS).min(max_delta);
        let mut refined = best_delta;
        let mut best_key: Option<(u32, u64)> = None;
        for delta in lo..=hi {
            let canvas_y = (total_h - content_h - delta) as usize;
            let mut matched = 0u32;
            let mut l1 = 0u64;
            for &i in &info_rows {
                let a = &self.sigs[canvas_y + i as usize];
                let b = &new.sigs[(ct + i) as usize];
                if sig_match(a, b) {
                    matched += 1;
                }
                l1 += u64::from(row_l1(a, b));
            }
            let sc = matched as f32 / denom;
            if sc < min_ratio {
                continue;
            }
            let better = match best_key {
                None => true,
                Some((bm, bl1)) => matched > bm || (matched == bm && l1 < bl1),
            };
            if better {
                best_key = Some((matched, l1));
                refined = delta;
            }
        }
        Some(refined)
    }
}

/// 条带匹配参数。
#[derive(Debug, Clone, Copy)]
pub struct Params {
    /// 判定「重叠区一致」的最低得分（有信息量行中匹配的占比，0.0~1.0）。
    pub min_ratio: f32,
    /// 固定页眉 / 页脚的最小高度（像素），低于此值不认定为固定区域。
    pub min_fixed: u32,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            min_ratio: 0.6,
            min_fixed: 8,
        }
    }
}

/// 拼接结果。
#[derive(Debug, Clone, Copy)]
pub struct Match {
    /// 新帧相对上一帧的滚动像素数：>0 内容上移（向下滚动），<0 内容下移（向上滚动），0 无位移。
    pub offset: i32,
    /// 新帧中应拼入画布的行区间 `[start, end)`（全帧坐标，已排除固定区域与重叠部分）。
    pub start: u32,
    /// 行区间结束（不含）。
    pub end: u32,
    /// 定位是否可信（匹配行占比达标）。
    pub confident: bool,
}

/// 在两帧间定位滚动偏移（基础整宽测试入口）。
#[cfg(test)]
pub fn locate(prev: &Signs, new: &Signs, h: u32, fixed_top: u32, fixed_bottom: u32, params: &Params) -> Match {
    locate_smart(prev, new, 0, h, fixed_top, fixed_bottom, &[], 0, params)
}

/// 智能增强条带定位：
/// 1. 排除已知静态列区间；
/// 2. 检测到「宽静态侧栏 + 滚动正文」分栏结构时优先用自动移动通道解锁（既破死锁也破误判 Still）；
/// 3. 常规全宽定位（含邻域截断 L1 精调与周期表行反向歧义校验）；
/// 4. 以上均失败时启用零均值高通边缘回退（兼容固定渐变背景与 Windows 11 Mica/Acrylic）。
///
/// `preferred_dir`: 已建立的滚动方向（`+1` 向下、`-1` 向上、`0` 未建立），用于在周期重复表行中防止误翻反向。
#[allow(clippy::too_many_arguments)]
pub fn locate_smart(
    prev: &Signs,
    new: &Signs,
    w: u32,
    h: u32,
    fixed_top: u32,
    fixed_bottom: u32,
    static_masks: &[(u32, u32, [u8; 4])],
    preferred_dir: i8,
    params: &Params,
) -> Match {
    let (ps, ns): (&[RowSig], &[RowSig]) = (&prev.sigs, &new.sigs);
    if ps.len() < h as usize || ns.len() < h as usize {
        return no_match(h);
    }
    let ct = fixed_top;
    let content_h = h.saturating_sub(fixed_top + fixed_bottom);
    if content_h < 8 {
        return no_match(h);
    }

    let excluded = fallback::excluded_mask_from_ranges(w, static_masks);
    let base_mask = if excluded == 0 { u16::MAX } else { !excluded };

    // 若同时存在明显静止纹理侧栏和明显滚动正文列，优先尝试在移动通道内定位
    let moving_mask = fallback::detect_moving_lane_mask(ps, ns, ct, content_h, base_mask);
    if let Some(mm) = moving_mask
        && let Some(lane_hit) = fallback::try_moving_lane_locate(ps, ns, h, ct, content_h, mm, params)
    {
        return lane_hit;
    }

    // 常规路径：若排除了静态列则走列掩码定位，否则走最快的全宽路径
    let primary = if base_mask == u16::MAX {
        locate_full_width(ps, ns, h, ct, content_h, preferred_dir, params)
    } else {
        fallback::locate_on_mask(ps, ns, h, ct, content_h, base_mask, params).0
    };
    if primary.confident {
        return primary;
    }

    // 高通边缘回退：拯救固定背景渐变 / Mica / 轻微全局亮度漂移页面
    let edge_mask = moving_mask.unwrap_or(base_mask);
    if let Some(grad_hit) = gradient::locate_gradient_fallback(prev, new, h, ct, content_h, edge_mask) {
        return grad_hit;
    }

    primary
}

fn locate_full_width(
    ps: &[RowSig],
    ns: &[RowSig],
    h: u32,
    ct: u32,
    content_h: u32,
    preferred_dir: i8,
    params: &Params,
) -> Match {
    let min_overlap = (content_h / 5).max(8);
    let max_shift = content_h.saturating_sub(min_overlap).max(1);
    let pre = info_prefix(ps);

    let mut best: Option<(f32, f32, u32, bool)> = None;
    let mut best_down: Option<(f32, f32, u32)> = None;
    let mut best_up: Option<(f32, f32, u32)> = None;
    let mut need_rank = 0.0f32;
    match score(ps, ns, &pre, ct, content_h, 0, false, 0.0, 0.0) {
        Some((sc, rank)) => {
            if sc >= params.min_ratio {
                best = Some((rank, sc, 0, false));
                need_rank = (rank - TIE_EPS).max(0.0);
            }
        }
        None => {
            let eq = (0..content_h)
                .filter(|i| sig_match(&ps[(ct + i) as usize], &ns[(ct + i) as usize]))
                .count() as u32;
            if eq as f32 / content_h as f32 >= params.min_ratio {
                return still(h);
            }
        }
    }
    for s in 1..=max_shift {
        for up in [false, true] {
            // 双向各独立跟踪一个最高匹配度峰（门槛低至 min_ratio），以识别周期重复行下的反向歧义
            let floor_rank = if up {
                best_up.map_or(0.0, |(r, _, _)| (r - TIE_EPS).max(0.0))
            } else {
                best_down.map_or(0.0, |(r, _, _)| (r - TIE_EPS).max(0.0))
            };
            let min_r = need_rank.min(floor_rank);
            let Some((sc, rank)) = score(ps, ns, &pre, ct, content_h, s, up, params.min_ratio, min_r) else {
                continue;
            };
            let dir_slot = if up { &mut best_up } else { &mut best_down };
            if dir_slot.is_none_or(|(br, bsc, _)| sc > bsc + 0.01 || ((sc - bsc).abs() <= 0.01 && rank > br)) {
                *dir_slot = Some((rank, sc, s));
            }
            let better = match best {
                None => true,
                Some((br, _, bs, bup)) => {
                    let same_side = (bs == 0) || (up == bup);
                    if same_side && s.abs_diff(bs) <= REFINE_RADIUS * 2 {
                        rank > br
                    } else {
                        rank > br + TIE_EPS
                    }
                }
            };
            if better {
                best = Some((rank, sc, s, up));
                need_rank = (rank - TIE_EPS).max(0.0);
            }
        }
    }

    let Some((_, sc, mut bs, mut bup)) = best else {
        return no_match(h);
    };
    if sc < params.min_ratio {
        return no_match(h);
    }

    // 周期重复表格行歧义保护：当已建立滚动方向（preferred_dir != 0）且正反两方向均达极高匹配率（>= 0.90）
    // 几乎打平时，遵循已建立方向，避免例如周期 40px 的表格下滚 30px 被误翻成上滚 10px。
    if bs != 0
        && preferred_dir != 0
        && let (Some((_, sc_d, sd)), Some((_, sc_u, su))) = (best_down, best_up)
        && sc_d >= 0.90
        && sc_u >= 0.90
        && (sc_d - sc_u).abs() <= 0.03
    {
        if preferred_dir > 0 {
            bs = sd;
            bup = false;
        } else {
            bs = su;
            bup = true;
        }
    }

    let (s, up) = refine_shift(ps, ns, &pre, ct, content_h, max_shift, bs, bup, params.min_ratio);
    if s == 0 {
        still(h)
    } else if up {
        up_match(ct, s)
    } else {
        down_match(ct, content_h, s)
    }
}

#[allow(clippy::too_many_arguments)]
fn refine_shift(
    ps: &[RowSig],
    ns: &[RowSig],
    pre: &[u32],
    ct: u32,
    ch: u32,
    max_shift: u32,
    bs: u32,
    bup: bool,
    min_ratio: f32,
) -> (u32, bool) {
    let center = if bs == 0 {
        0i32
    } else if bup {
        -(bs as i32)
    } else {
        bs as i32
    };
    let r = REFINE_RADIUS as i32;
    let limit = max_shift as i32;
    let lo = (center - r).max(-limit);
    let hi = (center + r).min(limit);

    let mut best_signed = center;
    let mut best_key: Option<(f32, f32)> = None;
    for cand in lo..=hi {
        let s = cand.unsigned_abs();
        let up = cand < 0;
        let overlap = ch - s;
        let (a0, b0) = if up { (ct, ct + s) } else { (ct + s, ct) };
        let total = pre[(a0 + overlap) as usize] - pre[a0 as usize];
        if total < MIN_INFO_ROWS {
            continue;
        }
        let mut matched = 0u32;
        let mut l1 = 0u64;
        for i in 0..overlap {
            let a = &ps[(a0 + i) as usize];
            if !a.info {
                continue;
            }
            let b = &ns[(b0 + i) as usize];
            if sig_match(a, b) {
                matched += 1;
            }
            l1 += u64::from(row_l1(a, b));
        }
        let ratio = matched as f32 / total as f32;
        if ratio < min_ratio {
            continue;
        }
        let mean_l1 = l1 as f32 / total as f32;
        let better = match best_key {
            None => true,
            Some((br, bl1)) => {
                if (ratio - br).abs() <= 0.02 {
                    mean_l1 + 0.25 < bl1 || ((mean_l1 - bl1).abs() <= 0.25 && s < best_signed.unsigned_abs())
                } else {
                    ratio > br
                }
            }
        };
        if better {
            best_key = Some((ratio, mean_l1));
            best_signed = cand;
        }
    }
    (best_signed.unsigned_abs(), best_signed < 0)
}

fn info_prefix(sigs: &[RowSig]) -> Vec<u32> {
    let mut pre = Vec::with_capacity(sigs.len() + 1);
    pre.push(0);
    for s in sigs {
        let last = pre[pre.len() - 1];
        pre.push(last + u32::from(s.info));
    }
    pre
}

#[allow(clippy::too_many_arguments)]
fn score(
    ps: &[RowSig],
    ns: &[RowSig],
    pre: &[u32],
    ct: u32,
    ch: u32,
    s: u32,
    up: bool,
    min_ratio: f32,
    need_rank: f32,
) -> Option<(f32, f32)> {
    let overlap = ch - s;
    let (a0, b0) = if up { (ct, ct + s) } else { (ct + s, ct) };
    let total = pre[(a0 + overlap) as usize] - pre[a0 as usize];
    if total < MIN_INFO_ROWS {
        return None;
    }
    let denom = total as f32;
    let rank_denom = denom + RANK_PRIOR;
    let min_matched = (min_ratio * denom).max(need_rank * rank_denom);
    if denom < min_matched {
        return None;
    }
    let mut matched = 0u32;
    let mut seen = 0u32;
    for i in 0..overlap {
        let a = &ps[(a0 + i) as usize];
        if !a.info {
            continue;
        }
        seen += 1;
        if sig_match(a, &ns[(b0 + i) as usize]) {
            matched += 1;
        } else if ((matched + (total - seen)) as f32) < min_matched {
            return None;
        }
    }
    let ratio = matched as f32 / denom;
    let rank = matched as f32 / rank_denom;
    if ratio < min_ratio {
        return None;
    }
    Some((ratio, rank))
}

pub(super) fn no_match(h: u32) -> Match {
    Match {
        offset: 0,
        start: h,
        end: h,
        confident: false,
    }
}

pub(super) fn still(h: u32) -> Match {
    Match {
        offset: 0,
        start: h,
        end: h,
        confident: true,
    }
}

pub(super) fn down_match(ct: u32, content_h: u32, s: u32) -> Match {
    Match {
        offset: s as i32,
        start: ct + content_h - s,
        end: ct + content_h,
        confident: true,
    }
}

pub(super) fn up_match(ct: u32, s: u32) -> Match {
    Match {
        offset: -(s as i32),
        start: ct,
        end: ct + s,
        confident: true,
    }
}

#[cfg(test)]
mod tests;
