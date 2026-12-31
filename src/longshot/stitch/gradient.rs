// SPDX-License-Identifier: GPL-3.0-only
//! 零均值高通边缘回退定位（从 `fallback.rs` 拆出）：
//! 当页面在固定渐变背景、Windows 11 Mica/Acrylic 半透明底或固定壁纸上滚动，
//! 导致整行绝对亮度随垂直位置漂移而击穿常规容差时，用去均值水平对比度轮廓匹配。
//!
//! 粗扫使用行抽样遍历**所有整数位移**（消除仅扫偶数位移的奇偶盲区，同时将 1080p/4K
//! 最坏开销压缩约 25 倍），随后对前若干互不相邻的候选峰做全分辨率逐像素精调，
//! 并在同一精度下做次峰显著性校验，防止噪声或周期图案误锁。

use super::{BUCKETS, MIN_INFO_ROWS, Match, RANK_PRIOR, RowSig, SEGS, SUBS, Signs, down_match, up_match};

/// 高通边缘回退单行最小水平对比度（过滤纯白/纯灰平坦行）。
const EDGE_MIN_CONTRAST: i32 = 24;
/// 高通边缘回退单行归一化相似度门槛（1.0 = 完全一致）。
const EDGE_MIN_SIM: f32 = 0.80;
/// 高通边缘回退主峰与非邻域次峰的最小差距（防止随机噪声或周期伪峰误锁）。
const EDGE_PEAK_MARGIN: f32 = 0.055;
/// 粗扫目标最大采样行数（无论 1080p 还是 4K，单候选位移最多评估约 96 行）。
const COARSE_TARGET_ROWS: usize = 96;
/// 互不相邻峰之间的最小间隔（像素）。
const PEAK_SEP: i32 = 8;
/// 粗扫后送入全分辨率精调的分离峰数量。
const TOP_PEAKS: usize = 4;

/// 去均值水平高通轮廓（对整行固定背景渐变 / Mica / Acrylic 垂直亮度漂移完全免疫）。
struct EdgeRow {
    vals: [i16; BUCKETS],
    energy: i32,
    valid: bool,
}

fn build_edge_rows(sigs: &[RowSig], ct: u32, ch: u32, bucket_idxs: &[usize]) -> Vec<EdgeRow> {
    let nb = bucket_idxs.len();
    let mut out = Vec::with_capacity(ch as usize);
    if nb < 4 {
        return out;
    }
    for i in 0..ch as usize {
        let sig = &sigs[ct as usize + i];
        let mut sum = 0i32;
        let mut luma = [0i16; BUCKETS];
        for &bi in bucket_idxs {
            let b = sig.buckets[bi];
            // 近似亮度 (2*G + R + B) / 4，ClearType 下同样守恒
            let yv = ((i32::from(b.g) * 2 + i32::from(b.rb_sum)) / 4) as i16;
            luma[bi] = yv;
            sum += i32::from(yv);
        }
        let mean = (sum / nb as i32) as i16;
        let mut vals = [0i16; BUCKETS];
        let mut energy = 0i32;
        for &bi in bucket_idxs {
            let d = luma[bi] - mean;
            vals[bi] = d;
            energy += i32::from(d.abs());
        }
        out.push(EdgeRow {
            vals,
            energy,
            valid: energy >= EDGE_MIN_CONTRAST,
        });
    }
    out
}

/// 高通边缘回退定位：仅当常规与移动通道定位均失败时启用。
/// 靠全奇偶整数粗扫 + 多峰全分辨率精调 + 同精度次峰显著性校验，确保 Mica/渐变页可锁且噪声/过滚不误锁。
pub(super) fn locate_gradient_fallback(
    prev: &Signs,
    new: &Signs,
    _h: u32,
    ct: u32,
    content_h: u32,
    col_mask: u16,
) -> Option<Match> {
    if content_h < 20 || col_mask.count_ones() < 2 {
        return None;
    }
    let mut bucket_idxs = [0usize; BUCKETS];
    let mut nb = 0usize;
    for k in 0..SEGS {
        if col_mask & (1u16 << k) != 0 {
            for j in 0..SUBS {
                bucket_idxs[nb] = k * SUBS + j;
                nb += 1;
            }
        }
    }
    if nb < 4 {
        return None;
    }
    let active_buckets = &bucket_idxs[..nb];

    let pe = build_edge_rows(prev.as_slice(), ct, content_h, active_buckets);
    let ne = build_edge_rows(new.as_slice(), ct, content_h, active_buckets);
    if pe.len() < content_h as usize || ne.len() < content_h as usize {
        return None;
    }

    let min_overlap = (content_h / 5).max(12);
    let max_shift = content_h.saturating_sub(min_overlap);
    if max_shift == 0 {
        return None;
    }

    let score_shift = |signed: i32, row_step: usize, min_rows: u32| -> Option<(f32, f32)> {
        let s = signed.unsigned_abs();
        let up = signed < 0;
        let overlap = (content_h - s) as usize;
        let (a0, b0) = if up { (0usize, s as usize) } else { (s as usize, 0usize) };
        let mut count = 0u32;
        let mut sim_sum = 0.0f32;
        let mut i = 0usize;
        while i < overlap {
            let ea = &pe[a0 + i];
            let eb = &ne[b0 + i];
            if ea.valid && eb.valid {
                let mut diff = 0i32;
                for &bi in active_buckets {
                    diff += i32::from((ea.vals[bi] - eb.vals[bi]).abs());
                }
                let denom = (ea.energy + eb.energy).max(1) as f32;
                let sim = (1.0 - (diff as f32 / denom)).clamp(0.0, 1.0);
                sim_sum += sim;
                count += 1;
            }
            i += row_step;
        }
        if count < min_rows {
            return None;
        }
        let mean_sim = sim_sum / count as f32;
        let prior = (RANK_PRIOR / row_step as f32).max(2.0);
        let rank = sim_sum / (count as f32 + prior);
        Some((mean_sim, rank))
    };

    // 1) 全整数位移粗扫（同时覆盖奇/偶位移，避免细密栅格条纹被步长 2 漏掉），
    // 通过行步长抽样把 1080p/4K 粗扫控制在常数级行数内。
    let row_step = ((content_h as usize) / COARSE_TARGET_ROWS).max(1);
    let coarse_min_rows = (MIN_INFO_ROWS as usize).div_ceil(row_step).max(3) as u32;
    let limit = max_shift as i32;
    let mut coarse: Vec<(i32, f32)> = Vec::with_capacity((limit as usize) * 2);
    for cand in -limit..=limit {
        if cand == 0 {
            continue;
        }
        if let Some((_, rank)) = score_shift(cand, row_step, coarse_min_rows) {
            coarse.push((cand, rank));
        }
    }
    if coarse.is_empty() {
        return None;
    }
    coarse.sort_unstable_by(|a, b| b.1.total_cmp(&a.1));

    // 选出前 TOP_PEAKS 个互不相邻（间距 > PEAK_SEP）的粗峰，保证奇偶与远峰都有机会精查
    let mut seeds: Vec<i32> = Vec::with_capacity(TOP_PEAKS);
    for &(cand, _) in &coarse {
        if seeds.iter().all(|&s| (s - cand).abs() > PEAK_SEP) {
            seeds.push(cand);
            if seeds.len() >= TOP_PEAKS {
                break;
            }
        }
    }

    // 2) 对每个分离峰在 ±3px 范围内用全分辨率（row_step = 1）精调，得到同精度比较结果
    let mut refined_peaks: Vec<(i32, f32, f32)> = Vec::with_capacity(seeds.len());
    for seed in seeds {
        let mut local_best: Option<(i32, f32, f32)> = None;
        for c in (seed - 3).max(-limit)..=(seed + 3).min(limit) {
            if c == 0 {
                continue;
            }
            if let Some((sim, rank)) = score_shift(c, 1, MIN_INFO_ROWS) {
                let better = match local_best {
                    None => true,
                    Some((_, bs, br)) => sim > bs + 0.005 || ((sim - bs).abs() <= 0.005 && rank > br),
                };
                if better {
                    local_best = Some((c, sim, rank));
                }
            }
        }
        if let Some(hit) = local_best {
            refined_peaks.push(hit);
        }
    }
    if refined_peaks.is_empty() {
        return None;
    }
    refined_peaks.sort_unstable_by(|a, b| b.2.total_cmp(&a.2));

    let (best_s, best_sim, best_rank) = refined_peaks[0];
    if best_sim < EDGE_MIN_SIM {
        return None;
    }
    // 还要显著优于 s=0（同为全分辨率精度）
    if let Some((s0_sim, _)) = score_shift(0, 1, MIN_INFO_ROWS)
        && best_sim < s0_sim + 0.08
    {
        return None;
    }
    // 同精度次峰显著性校验：排除噪声与大面积周期假匹配
    let second_rank = refined_peaks[1..]
        .iter()
        .filter(|&&(c, _, _)| (c - best_s).abs() > PEAK_SEP)
        .map(|&(_, _, r)| r)
        .fold(0.0f32, f32::max);
    if best_rank < second_rank + EDGE_PEAK_MARGIN {
        return None;
    }

    let s = best_s.unsigned_abs();
    Some(if best_s < 0 {
        up_match(ct, s)
    } else {
        down_match(ct, content_h, s)
    })
}
