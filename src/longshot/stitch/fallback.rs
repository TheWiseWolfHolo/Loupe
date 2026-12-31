// SPDX-License-Identifier: GPL-3.0-only
//! 自动移动通道发现与列掩码定位（从 `stitch.rs` 拆出）：
//! 当选区同时包含宽侧边栏/固定导航列与滚动正文列时，自动筛出真正发生位移的列分段子集做定位，
//! 解决左右分栏布局下的匹配死锁与误判静止，同时拒绝仅由窄局部动画（如窄行情条/角标）触发的误滚。

use super::{
    MIN_INFO_ROWS, Match, Params, RANK_PRIOR, REFINE_RADIUS, RowSig, SEGS, SUBS, TIE_EPS, down_match, no_match, seg_eq,
    still, up_match,
};

/// 移动通道的最低匹配占比要求。
const LANE_MIN_RATIO: f32 = 0.65;
/// 移动通道相比 s=0 必须具备的最小匹配占比增益，防局部动画误判为滚动。
const LANE_GAIN_OVER_STILL: f32 = 0.16;

/// 把已知全高静态列范围 `(a, b)` 映射到 `SEGS` 位掩码（`1` = 该段应排除）。
pub(super) fn excluded_mask_from_ranges(w: u32, ranges: &[(u32, u32, [u8; 4])]) -> u16 {
    if w == 0 || ranges.is_empty() {
        return 0;
    }
    let mut mask = 0u16;
    for k in 0..SEGS {
        let sa = (k as u32 * w) / SEGS as u32;
        let sb = ((k + 1) as u32 * w) / SEGS as u32;
        let seg_w = sb.saturating_sub(sa);
        if seg_w == 0 {
            continue;
        }
        let mut covered = 0u32;
        for &(a, b, _) in ranges {
            let ov = sb.min(b).saturating_sub(sa.max(a));
            covered = covered.saturating_add(ov);
        }
        // 仅当该段超过 70% 宽度落在已知静态列内时排除
        if covered * 10 >= seg_w * 7 {
            mask |= 1u16 << k;
        }
    }
    // 至少保留 2 个列段供匹配
    if (!mask).count_ones() < 2 { 0 } else { mask }
}

/// 分析 `[ct, ct + ch)` 内各列分段的变化分布，识别「静止侧栏 + 滚动正文」结构中的移动通道掩码。
/// 返回 `Some(moving_mask)` 仅当同时存在明显静止纹理段和明显变化段，且移动通道严格窄于 `base_mask`。
pub(super) fn detect_moving_lane_mask(ps: &[RowSig], ns: &[RowSig], ct: u32, ch: u32, base_mask: u16) -> Option<u16> {
    if ch < 16 || base_mask.count_ones() < 3 {
        return None;
    }
    let mut changed = [0u32; SEGS];
    let mut active = [0u32; SEGS];
    for i in 0..ch as usize {
        let a = &ps[ct as usize + i];
        let b = &ns[ct as usize + i];
        let act = a.active | b.active;
        for k in 0..SEGS {
            let bit = 1u16 << k;
            if base_mask & bit == 0 {
                continue;
            }
            if act & bit != 0 {
                active[k] += 1;
            }
            if !seg_eq(a, b, k) {
                changed[k] += 1;
            }
        }
    }

    let max_ch = changed.iter().copied().max().unwrap_or(0);
    let min_moving = (ch / 12).max(6);
    if max_ch < min_moving {
        return None;
    }
    let max_static_ch = (ch / 16).max(2);
    let min_static_act = (ch / 10).max(6);

    let mut moving_mask = 0u16;
    let mut static_textured = 0u32;
    for k in 0..SEGS {
        let bit = 1u16 << k;
        if base_mask & bit == 0 {
            continue;
        }
        if changed[k] >= min_moving && changed[k] * 3 >= max_ch {
            moving_mask |= bit;
        } else if active[k] >= min_static_act && changed[k] <= max_static_ch {
            static_textured += 1;
        }
    }

    let moving_segs = moving_mask.count_ones();
    let base_segs = base_mask.count_ones();
    // 至少占据有效宽度的 25%（16 段至少 4 段；若已排除大片静态列则至少 2 段）
    // 且移动段数不少于静止纹理段的 1/3，避免页面主体静止、仅边缘 1~2 段行情/通知条滚动时误判整页滚动。
    let min_moving_segs = if base_segs <= 8 { 2 } else { 4 };
    if static_textured > 0
        && moving_segs >= min_moving_segs
        && moving_segs.saturating_mul(3) >= static_textured
        && moving_mask != base_mask
    {
        Some(moving_mask)
    } else {
        None
    }
}

/// 仅在指定列分段掩码 `col_mask` 上判断两行是否一致。
#[inline]
pub(super) fn sig_match_masked(a: &RowSig, b: &RowSig, col_mask: u16) -> bool {
    if col_mask == u16::MAX {
        return super::sig_match(a, b);
    }
    let masked_total = col_mask.count_ones() as usize;
    if masked_total == 0 {
        return false;
    }
    let union = (a.active | b.active) & col_mask;
    if union == 0 {
        let mut eq = 0usize;
        for k in 0..SEGS {
            if (col_mask & (1u16 << k)) != 0 && seg_eq(a, b, k) {
                eq += 1;
            }
        }
        return eq * 4 >= masked_total * 3;
    }
    let n_active = union.count_ones() as usize;
    let min_active = (n_active * 5).div_ceil(8);
    let mut eq_active = 0usize;
    for k in 0..SEGS {
        let bit = 1u16 << k;
        if col_mask & bit == 0 {
            continue;
        }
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

/// 仅统计 `col_mask` 内截断 L1 误差（邻域精调用）。
#[inline]
fn row_l1_masked(a: &RowSig, b: &RowSig, col_mask: u16) -> u32 {
    let mut total = 0u32;
    for k in 0..SEGS {
        if col_mask & (1u16 << k) == 0 {
            continue;
        }
        let base = k * SUBS;
        let mut seg_err = 0u32;
        for j in 0..SUBS {
            let ba = a.buckets[base + j];
            let bb = b.buckets[base + j];
            seg_err += u32::from(ba.g.abs_diff(bb.g))
                + u32::from(ba.rb_sum.abs_diff(bb.rb_sum))
                + u32::from(ba.r.abs_diff(bb.r) / 4);
        }
        total += seg_err.min(super::SEG_L1_CAP);
    }
    total
}

/// 在指定列掩码 `col_mask` 上定位位移，并返回 `(Match, best_ratio, s0_ratio)`。
#[allow(clippy::too_many_arguments)]
pub(super) fn locate_on_mask(
    ps: &[RowSig],
    ns: &[RowSig],
    h: u32,
    ct: u32,
    content_h: u32,
    col_mask: u16,
    params: &Params,
) -> (Match, f32, f32) {
    if content_h < 8 || col_mask.count_ones() < 2 {
        return (no_match(h), 0.0, 0.0);
    }
    // 按列掩码单独计算有效行标记（只看掩码列内是否发生变化，避免侧栏文本灌水）
    let mut info = vec![false; content_h as usize];
    let mut last: Option<&RowSig> = None;
    for i in 0..content_h as usize {
        let cur = &ps[ct as usize + i];
        let distinct = match last {
            None => true,
            Some(prev) => row_distinct_masked(prev, cur, col_mask),
        };
        if distinct {
            info[i] = true;
            last = Some(cur);
        }
    }
    let mut pre = Vec::with_capacity(content_h as usize + 1);
    pre.push(0u32);
    for &f in &info {
        pre.push(pre[pre.len() - 1] + u32::from(f));
    }

    let min_overlap = (content_h / 5).max(8);
    let max_shift = content_h.saturating_sub(min_overlap).max(1);
    let min_ratio = params.min_ratio;

    let eval_s = |s: u32, up: bool, need_ratio: f32, need_rank: f32| -> Option<(f32, f32)> {
        let overlap = content_h - s;
        let (a0, b0) = if up { (0u32, s) } else { (s, 0u32) };
        let total = pre[(a0 + overlap) as usize] - pre[a0 as usize];
        if total < MIN_INFO_ROWS {
            return None;
        }
        let denom = total as f32;
        let rank_denom = denom + RANK_PRIOR;
        let min_matched = (need_ratio * denom).max(need_rank * rank_denom);
        if denom < min_matched {
            return None;
        }
        let mut matched = 0u32;
        let mut seen = 0u32;
        for i in 0..overlap as usize {
            if !info[a0 as usize + i] {
                continue;
            }
            seen += 1;
            if sig_match_masked(&ps[(ct + a0) as usize + i], &ns[(ct + b0) as usize + i], col_mask) {
                matched += 1;
            } else if ((matched + (total - seen)) as f32) < min_matched {
                return None;
            }
        }
        let ratio = matched as f32 / denom;
        if ratio < need_ratio {
            return None;
        }
        Some((ratio, matched as f32 / rank_denom))
    };

    let s0_eval = eval_s(0, false, 0.0, 0.0);
    let s0_ratio = s0_eval.map_or(0.0, |(r, _)| r);
    let mut best: Option<(f32, f32, u32, bool)> = None;
    let mut need_rank = 0.0f32;
    if let Some((sc, rank)) = s0_eval
        && sc >= min_ratio
    {
        best = Some((rank, sc, 0, false));
        need_rank = (rank - TIE_EPS).max(0.0);
    }

    for s in 1..=max_shift {
        for up in [false, true] {
            let Some((sc, rank)) = eval_s(s, up, min_ratio, need_rank) else {
                continue;
            };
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

    let Some((_, best_sc, bs, bup)) = best else {
        return (no_match(h), 0.0, s0_ratio);
    };
    if best_sc < min_ratio {
        return (no_match(h), best_sc, s0_ratio);
    }

    // 邻域截断 L1 精调
    let center = if bs == 0 {
        0i32
    } else if bup {
        -(bs as i32)
    } else {
        bs as i32
    };
    let r = REFINE_RADIUS as i32;
    let limit = max_shift as i32;
    let mut best_signed = center;
    let mut best_ratio = best_sc;
    let mut best_key: Option<(f32, f32)> = None;
    for cand in (center - r).max(-limit)..=(center + r).min(limit) {
        let s = cand.unsigned_abs();
        let up = cand < 0;
        let overlap = content_h - s;
        let (a0, b0) = if up { (0u32, s) } else { (s, 0u32) };
        let total = pre[(a0 + overlap) as usize] - pre[a0 as usize];
        if total < MIN_INFO_ROWS {
            continue;
        }
        let mut matched = 0u32;
        let mut l1 = 0u64;
        for i in 0..overlap as usize {
            if !info[a0 as usize + i] {
                continue;
            }
            let a = &ps[(ct + a0) as usize + i];
            let b = &ns[(ct + b0) as usize + i];
            if sig_match_masked(a, b, col_mask) {
                matched += 1;
            }
            l1 += u64::from(row_l1_masked(a, b, col_mask));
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
            best_ratio = ratio;
        }
    }

    let s = best_signed.unsigned_abs();
    let m = if s == 0 {
        still(h)
    } else if best_signed < 0 {
        up_match(ct, s)
    } else {
        down_match(ct, content_h, s)
    };
    (m, best_ratio, s0_ratio)
}

#[inline]
fn row_distinct_masked(a: &RowSig, b: &RowSig, col_mask: u16) -> bool {
    if (a.active & col_mask) != (b.active & col_mask) {
        return true;
    }
    for k in 0..SEGS {
        if col_mask & (1u16 << k) == 0 {
            continue;
        }
        let base = k * SUBS;
        for j in 0..SUBS {
            let ba = a.buckets[base + j];
            let bb = b.buckets[base + j];
            if ba.g.abs_diff(bb.g) > 2 || ba.rb_sum.abs_diff(bb.rb_sum) > 3 || ba.r.abs_diff(bb.r) > 6 {
                return true;
            }
        }
    }
    false
}

/// 尝试在移动通道上解锁（解决宽侧边栏拖死整行匹配或误判 Still 的问题）。
#[allow(clippy::too_many_arguments)]
pub(super) fn try_moving_lane_locate(
    ps: &[RowSig],
    ns: &[RowSig],
    h: u32,
    ct: u32,
    content_h: u32,
    moving_mask: u16,
    params: &Params,
) -> Option<Match> {
    let lane_params = Params {
        min_ratio: params.min_ratio.max(LANE_MIN_RATIO),
        min_fixed: params.min_fixed,
    };
    let (m, best_ratio, s0_ratio) = locate_on_mask(ps, ns, h, ct, content_h, moving_mask, &lane_params);
    if m.confident
        && m.offset != 0
        && best_ratio >= lane_params.min_ratio
        && best_ratio >= s0_ratio + LANE_GAIN_OVER_STILL
    {
        Some(m)
    } else {
        None
    }
}
