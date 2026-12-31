// SPDX-License-Identifier: GPL-3.0-only
//! 选区平移/沿滚动轴缩放时的画布重同步定位（从 `engine.rs` 拆出，复用 `stitch` 行签名）。

use std::sync::Arc;

use super::super::stitch::{self, RowSig, Signs};
use super::{Canvas, Segment};

enum ResyncFail {
    NoOverlap,
    Ambiguous,
}

const RESYNC_MIN_INFO_ROWS: u32 = 6;
const RESYNC_RANK_PRIOR: f32 = 16.0;
const RESYNC_TIE_EPS: f32 = 0.015;
const RESYNC_REFINE_RADIUS: i64 = 6;
const RESYNC_MIN_RATIO: f32 = 0.72;

/// 核对新帧 `[y0, y0 + band_h)` 是否仍与已锁定的首屏页眉/页脚一致。
fn band_matches(saved_band: &[u8], frame: &[u8], w: u32, band_h: u32, y0: u32) -> bool {
    let stride = w as usize * 4;
    let band_bytes = band_h as usize * stride;
    if band_h == 0 || w == 0 || saved_band.len() < band_bytes {
        return false;
    }
    let start = y0 as usize * stride;
    if frame.len() < start + band_bytes {
        return false;
    }
    let mut matched = 0u32;
    for i in 0..band_h as usize {
        let a = stitch::compute_row_sig(&saved_band[i * stride..(i + 1) * stride], w);
        let b = stitch::compute_row_sig(&frame[start + i * stride..start + (i + 1) * stride], w);
        if stitch::sig_match(&a, &b) {
            matched += 1;
        }
    }
    matched.saturating_mul(5) >= band_h.saturating_mul(4)
}

impl Canvas {
    /// 选区平移或沿滚动轴缩放后保留已拼画布：先拿新视口当前帧与已提交画布对齐，
    /// 有唯一可靠重叠时同步参考帧并补齐露出边界；找不到重叠或重叠不唯一时拒绝盲接并保持原状态完整。
    pub fn resync_reference(&mut self, frame: &[u8], h: u32) -> Result<(), String> {
        let need = (self.w as usize)
            .checked_mul(h as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| "选区帧尺寸溢出".to_string())?;
        if h == 0 || frame.len() < need {
            return Err("选区帧尺寸不符".into());
        }
        if self.content_rows == 0 {
            self.first = Some(frame[..need].to_vec());
            self.still_run = 0;
            self.last_fail = None;
            return Ok(());
        }

        let new_scan_top = if self.header_h > 0
            && h > self.header_h.saturating_add(8)
            && band_matches(&self.header, frame, self.w, self.header_h, 0)
        {
            self.header_h
        } else {
            0
        };
        let new_scan_bottom = if self.footer_h > 0
            && h > new_scan_top.saturating_add(self.footer_h).saturating_add(8)
            && band_matches(&self.footer, frame, self.w, self.footer_h, h - self.footer_h)
        {
            self.footer_h
        } else {
            0
        };

        let ct = new_scan_top;
        let cb = h.saturating_sub(new_scan_bottom);
        let ch = cb.saturating_sub(ct);
        let band_canvas_y = match self.locate_band_in_canvas(frame, ct, cb) {
            Ok(y) => y,
            Err(ResyncFail::NoOverlap) => {
                return Err("选区偏移过大未找到重叠，请移回或重新开始".into());
            }
            Err(ResyncFail::Ambiguous) => {
                return Err("选区重叠不唯一，请微调选区或重新开始".into());
            }
        };

        let prepend_rows = if band_canvas_y < 0 { (-band_canvas_y) as u32 } else { 0 };
        let c_end = self.content_rows as i64;
        let band_end = band_canvas_y + i64::from(ch);
        let append_rows = if band_end > c_end { (band_end - c_end) as u32 } else { 0 };
        if self
            .content_rows
            .saturating_add(prepend_rows)
            .saturating_add(append_rows)
            > self.max_height
        {
            return Err("已达高度上限，无法扩展选区".into());
        }

        let ns = Signs::new(frame, self.w, h);
        if prepend_rows > 0 {
            self.rows.prepend_masked(frame, ct, ct + prepend_rows, &self.masks);
            self.history_sigs.prepend_from(&ns, ct, ct + prepend_rows);
            self.segments.push(Segment {
                prepended: true,
                rows: prepend_rows,
                prior_footer: None,
            });
        }
        if append_rows > 0 {
            let prior_footer = (new_scan_bottom != 0).then(|| Arc::clone(&self.footer));
            self.rows.append_masked(frame, cb - append_rows, cb, &self.masks);
            self.history_sigs.append_from(&ns, cb - append_rows, cb);
            self.segments.push(Segment {
                prepended: false,
                rows: append_rows,
                prior_footer,
            });
        }
        self.content_rows = self.rows.height();
        self.first = None;
        self.prev = frame[..need].to_vec();
        self.prev_sigs = ns;
        self.scan_fixed_top = new_scan_top;
        self.scan_fixed_bottom = new_scan_bottom;
        if new_scan_bottom != 0 {
            self.update_footer(frame);
        }
        self.prev_eff_top = new_scan_top;
        self.prev_eff_bottom = new_scan_bottom;
        self.prev_to_canvas = band_canvas_y + i64::from(prepend_rows) - i64::from(ct);
        self.prev_last_append = append_rows;
        self.prev_last_prepend = prepend_rows;
        self.fixed_done = true;
        self.masks.clear();
        self.mask_large_steps = 0;
        self.static_mask = super::super::static_mask::StaticMask::new(self.w, h);
        self.still_run = 0;
        self.last_fail = None;
        self.clamp_crops();
        Ok(())
    }

    /// 将候选帧的内容带 `frame[ct..cb)` 在已提交画布 `self.rows` 中定位，
    /// 返回 `frame[ct]` 对应的画布行号；无可靠重叠或存在远距离重复歧义时返回失败。
    fn locate_band_in_canvas(&self, frame: &[u8], ct: u32, cb: u32) -> Result<i64, ResyncFail> {
        let c = self.content_rows;
        let ch = cb.saturating_sub(ct);
        if self.w == 0 || ch < 8 || c < 8 {
            return Err(ResyncFail::NoOverlap);
        }
        let min_overlap = (ch.min(c) / 5).max(8);
        if min_overlap > ch || min_overlap > c {
            return Err(ResyncFail::NoOverlap);
        }

        let search_span = ch.max(self.prev_sigs.len()).saturating_mul(8).max(2048).min(c);
        let prev_top = (self.prev_to_canvas + i64::from(self.prev_eff_top)).clamp(0, i64::from(c)) as u32;
        let c_lo = c
            .saturating_sub(search_span)
            .min(prev_top.saturating_sub(ch.saturating_mul(4)));
        let c_hi = c;

        let mut canvas_sigs: Vec<RowSig> = Vec::with_capacity((c_hi - c_lo) as usize);
        for y in c_lo..c_hi {
            canvas_sigs.push(stitch::compute_row_sig(self.rows.row(y), self.w));
        }

        let stride = self.w as usize * 4;
        let mut frame_sigs: Vec<RowSig> = Vec::with_capacity(ch as usize);
        let mut last_info: Option<RowSig> = None;
        let mut masked_buf = if self.masks.is_empty() {
            Vec::new()
        } else {
            vec![0u8; stride]
        };
        for r in ct..cb {
            let off = r as usize * stride;
            let row_slice = if self.masks.is_empty() {
                &frame[off..off + stride]
            } else {
                masked_buf.copy_from_slice(&frame[off..off + stride]);
                for &(a, b, color) in &self.masks {
                    for x in a..b {
                        let px = x as usize * 4;
                        if px + 4 <= masked_buf.len() {
                            masked_buf[px..px + 4].copy_from_slice(&color);
                        }
                    }
                }
                &masked_buf
            };
            let mut sig = stitch::compute_row_sig(row_slice, self.w);
            sig.info = match &last_info {
                None => true,
                Some(prev) => stitch::row_distinct(prev, &sig),
            };
            if sig.info {
                last_info = Some(sig);
            }
            frame_sigs.push(sig);
        }

        let mut info_pre = Vec::with_capacity(frame_sigs.len() + 1);
        info_pre.push(0u32);
        for s in &frame_sigs {
            info_pre.push(info_pre[info_pre.len() - 1] + u32::from(s.info));
        }

        let min_ratio = self.params.min_ratio.max(RESYNC_MIN_RATIO);
        let y_min = if c_lo == 0 {
            -i64::from(ch) + i64::from(min_overlap)
        } else {
            i64::from(c_lo)
        };
        let y_max = i64::from(c) - i64::from(min_overlap);

        let eval = |y_canvas: i64| -> Option<(f32, f32, f32)> {
            let ov_c_start = y_canvas.max(i64::from(c_lo)) as u32;
            let ov_c_end = (y_canvas + i64::from(ch)).min(i64::from(c)) as u32;
            let ov_len = ov_c_end.saturating_sub(ov_c_start);
            if ov_len < min_overlap {
                return None;
            }
            let ov_f_start = (i64::from(ov_c_start) - y_canvas) as u32;
            let total_info = info_pre[(ov_f_start + ov_len) as usize] - info_pre[ov_f_start as usize];
            if total_info < RESYNC_MIN_INFO_ROWS {
                return None;
            }
            let mut matched = 0u32;
            let mut l1 = 0u64;
            let c_base = (ov_c_start - c_lo) as usize;
            let f_base = ov_f_start as usize;
            for i in 0..ov_len as usize {
                let fs = &frame_sigs[f_base + i];
                if !fs.info {
                    continue;
                }
                let cs = &canvas_sigs[c_base + i];
                if stitch::sig_match(cs, fs) {
                    matched += 1;
                }
                l1 += u64::from(stitch::row_l1(cs, fs));
            }
            let denom = total_info as f32;
            let ratio = matched as f32 / denom;
            if ratio < min_ratio {
                return None;
            }
            let rank = matched as f32 / (denom + RESYNC_RANK_PRIOR);
            let mean_l1 = l1 as f32 / denom;
            Some((rank, ratio, mean_l1))
        };

        let mut passing: Vec<(f32, f32, f32, i64)> = Vec::new();
        for y in y_min..=y_max {
            if let Some((rank, ratio, mean_l1)) = eval(y) {
                passing.push((rank, ratio, mean_l1, y));
            }
        }
        if passing.is_empty() {
            return Err(ResyncFail::NoOverlap);
        }

        let tail_hint = i64::from(c) - i64::from(ch);
        let mut coarse = passing[0];
        for &cand in &passing[1..] {
            let better = if (cand.0 - coarse.0).abs() <= RESYNC_TIE_EPS {
                cand.2 + 0.25 < coarse.2
                    || ((cand.2 - coarse.2).abs() <= 0.25 && (cand.3 - tail_hint).abs() < (coarse.3 - tail_hint).abs())
            } else {
                cand.0 > coarse.0
            };
            if better {
                coarse = cand;
            }
        }

        let ref_lo = (coarse.3 - RESYNC_REFINE_RADIUS).max(y_min);
        let ref_hi = (coarse.3 + RESYNC_REFINE_RADIUS).min(y_max);
        let mut refined = coarse;
        for y in ref_lo..=ref_hi {
            let Some((rank, ratio, mean_l1)) = eval(y) else {
                continue;
            };
            let better = if (ratio - refined.1).abs() <= 0.02 {
                mean_l1 + 0.25 < refined.2
                    || ((mean_l1 - refined.2).abs() <= 0.25 && (y - tail_hint).abs() < (refined.3 - tail_hint).abs())
            } else {
                ratio > refined.1
            };
            if better {
                refined = (rank, ratio, mean_l1, y);
            }
        }

        let cluster_gap = RESYNC_REFINE_RADIUS * 2;
        for &(rank, _, mean_l1, y) in &passing {
            if (y - refined.3).abs() > cluster_gap && rank + RESYNC_TIE_EPS >= refined.0 && mean_l1 <= refined.2 + 4.0 {
                return Err(ResyncFail::Ambiguous);
            }
        }

        Ok(refined.3)
    }
}
