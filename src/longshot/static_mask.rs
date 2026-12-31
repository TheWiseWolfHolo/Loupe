// SPDX-License-Identifier: GPL-3.0-only
//! 二维静止/悬浮元素检测与多帧无遮挡像素修复：
//!
//! 传统长截图仅能剔除紧贴顶/底边缘的整宽页眉页脚和全高侧栏，任何留有外边距的悬浮顶/底栏、
//! 右下角「回到顶部」/客服悬浮球、中部悬浮卡片或半透明阴影都会随滚动反复盖章。
//!
//! 本模块按 `8×8` 像素块跟踪视口内「原位不动但与滚动位移不符」的二维静止区域：
//! - 一旦内容从静止元素下方滚出至无遮挡视口区域，立即用新帧的无遮挡原像素覆盖修复画布；
//! - 首次确认静止块时对前几拍已写入画布的残留鬼影做回溯标记与即时修复；
//! - 为条带定位器输出高度静止的列分段掩码，避免宽侧栏拖垮整行匹配。

/// 静止元素检测块边长（物理像素）。
pub(super) const TILE: u32 = 8;
/// 单通道像素近似容差（兼容 ClearType 彩边、轻阴影抖动与 HDR 色调映射微漂）。
const STATIC_PX_TOL: u8 = 12;
/// 块内视为「原位一致」的最低采样占比（85%）。
const SAME_POS_NUM: u32 = 17;
const SAME_POS_DEN: u32 = 20;
/// 块内视为「与滚动位移不符」的最低采样占比（20%，过滤纯白留白与纵向纯色竖线）。
const DIFF_SHIFT_NUM: u32 = 1;
const DIFF_SHIFT_DEN: u32 = 5;
/// 确认二维静止块所需的累计滚动像素门槛（避开 1~5px 缓停微动误判，20px 一拍即可确认）。
const CONFIRM_SCROLL_PX: u16 = 20;
/// 单拍累计上限，避免超大单步一次性拉满后难衰减。
const MAX_STEP_CREDIT: u16 = 40;
/// 得分上限。
const MAX_SCORE: u16 = 200;
/// 悬浮卡片纯色内部补齐的最大搜索半径（块数，16 块 = 128px）。
const MAX_INTERIOR_GAP: usize = 16;

#[inline]
fn px_near(a: &[u8], b: &[u8]) -> bool {
    a[0].abs_diff(b[0]) <= STATIC_PX_TOL && a[1].abs_diff(b[1]) <= STATIC_PX_TOL && a[2].abs_diff(b[2]) <= STATIC_PX_TOL
}

/// 视口二维静止/悬浮元素跟踪器。
pub(super) struct StaticMask {
    w: u32,
    h: u32,
    gw: usize,
    gh: usize,
    /// 累计「原位不变且随位移失配」的滚动像素数。
    static_scroll: Vec<u16>,
    /// 累计「原位不变」的滚动像素数（用于封闭悬浮卡片内部空白区补齐）。
    same_streak: Vec<u16>,
    /// 经空间连通滤波后的核心静止块。
    confirmed: Vec<bool>,
    /// 修复掩码（核心块 + 封闭卡片内部 + 1 块边缘羽化，仅用于允许洁净帧覆盖修复，绝不涂平）。
    heal_mask: Vec<bool>,
    /// 本拍新进入 `heal_mask` 的块列表 `(tx, ty)`，供画布做首屏/前拍回溯修复。
    newly_masked: Vec<(usize, usize)>,
    any_masked: bool,
    /// 连续 1~3px 微滚时的参考帧与累计位移（达到 >= 6px 后一次性参与二维静止检测）。
    probe_frame: Vec<u8>,
    probe_accum: i32,
}

impl StaticMask {
    pub(super) fn new(w: u32, h: u32) -> Self {
        let gw = w.div_ceil(TILE) as usize;
        let gh = h.div_ceil(TILE) as usize;
        let n = gw.saturating_mul(gh);
        Self {
            w,
            h,
            gw,
            gh,
            static_scroll: vec![0; n],
            same_streak: vec![0; n],
            confirmed: vec![false; n],
            heal_mask: vec![false; n],
            newly_masked: Vec::new(),
            any_masked: false,
            probe_frame: Vec::new(),
            probe_accum: 0,
        }
    }

    pub(super) fn grid_width(&self) -> usize {
        self.gw
    }

    pub(super) fn word_count(&self) -> usize {
        self.gw.div_ceil(64)
    }

    pub(super) fn newly_masked(&self) -> &[(usize, usize)] {
        &self.newly_masked
    }

    /// 视口坐标 `(tx, ty)` 是否处于当前静止/悬浮遮挡掩码内。
    #[inline]
    pub(super) fn is_masked_tile(&self, tx: usize, ty: usize) -> bool {
        tx < self.gw && ty < self.gh && self.heal_mask[ty * self.gw + tx]
    }

    /// 视口行 `vy` 上 `tx` 块是否处于遮挡掩码内。
    #[inline]
    pub(super) fn is_masked_at_row(&self, tx: usize, vy: u32) -> bool {
        let ty = (vy / TILE) as usize;
        self.is_masked_tile(tx, ty)
    }

    /// 生成视口行 `vy` 的块级遮挡位图（每 64 块占一个 `u64`）。
    pub(super) fn row_occluded_bits(&self, vy: u32) -> Vec<u64> {
        let words = self.word_count();
        let mut out = vec![0u64; words];
        if !self.any_masked || self.gw == 0 || vy >= self.h {
            return out;
        }
        let ty = (vy / TILE) as usize;
        if ty >= self.gh {
            return out;
        }
        let row_base = ty * self.gw;
        for tx in 0..self.gw {
            if self.heal_mask[row_base + tx] {
                out[tx / 64] |= 1u64 << (tx % 64);
            }
        }
        out
    }

    /// 给定确认滚动位移 `offset`（>0 下滚，<0 上滚），更新视口内二维静止块估计。
    /// 返回是否存在有效静止掩码。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn update(
        &mut self,
        prev: &[u8],
        new: &[u8],
        w: u32,
        h: u32,
        offset: i32,
        exclude_top: u32,
        exclude_bottom: u32,
    ) -> bool {
        if w != self.w || h != self.h {
            *self = Self::new(w, h);
        }
        self.newly_masked.clear();
        if offset == 0 || self.gw == 0 || self.gh == 0 {
            return self.any_masked;
        }
        let stride = w as usize * 4;
        if prev.len() < stride * h as usize || new.len() < stride * h as usize {
            return self.any_masked;
        }
        // 连续 1~3px 精细微滚（如触控板平滑滚）：保留首帧参考并累计同向位移，凑满 6px 即触发检测。
        let owned_ref;
        let (cmp_prev, eff_offset): (&[u8], i32) = if offset.unsigned_abs() < 4 || self.probe_accum != 0 {
            if self.probe_frame.len() != stride * h as usize
                || (self.probe_accum != 0 && self.probe_accum.signum() != offset.signum())
            {
                self.probe_frame = prev[..stride * h as usize].to_vec();
                self.probe_accum = 0;
            }
            self.probe_accum = self.probe_accum.saturating_add(offset);
            if self.probe_accum.unsigned_abs() < 6 {
                return self.any_masked;
            }
            owned_ref = std::mem::take(&mut self.probe_frame);
            let total_off = std::mem::replace(&mut self.probe_accum, 0);
            (&owned_ref, total_off)
        } else {
            (prev, offset)
        };
        let shift = eff_offset.unsigned_abs();
        let prev = cmp_prev;
        let offset = eff_offset;

        let y_min = exclude_top.min(h);
        let y_max = h.saturating_sub(exclude_bottom).max(y_min);
        if y_max <= y_min + TILE {
            return self.any_masked;
        }
        let credit = (shift.min(u32::from(MAX_STEP_CREDIT))) as u16;
        let decay = (shift.saturating_mul(2).min(u32::from(MAX_SCORE))) as u16;

        let ty0 = (y_min / TILE) as usize;
        let ty1 = y_max.div_ceil(TILE).min(self.gh as u32) as usize;
        let mut partial_static = vec![false; self.gw * self.gh];

        for ty in 0..self.gh {
            let row_base = ty * self.gw;
            if ty < ty0 || ty >= ty1 {
                for tx in 0..self.gw {
                    self.static_scroll[row_base + tx] = 0;
                    self.same_streak[row_base + tx] = 0;
                }
                continue;
            }
            let py0 = (ty as u32 * TILE).max(y_min);
            let py1 = ((ty as u32 + 1) * TILE).min(y_max);
            for tx in 0..self.gw {
                let px0 = tx as u32 * TILE;
                let px1 = ((tx as u32 + 1) * TILE).min(w);
                let mut total = 0u32;
                let mut same_pos = 0u32;
                let mut shifted_total = 0u32;
                let mut diff_shifted = 0u32;

                let mut y = py0;
                while y < py1 {
                    let prev_y_i = i64::from(y) + i64::from(offset);
                    let rev_y_i = i64::from(y) - i64::from(offset);
                    let valid_fwd = prev_y_i >= i64::from(y_min) && prev_y_i < i64::from(y_max);
                    let valid_rev = !valid_fwd && rev_y_i >= i64::from(y_min) && rev_y_i < i64::from(y_max);
                    let row_p = y as usize * stride;
                    let row_n = row_p;
                    let row_ps = if valid_fwd { prev_y_i as usize * stride } else { 0 };
                    let row_nr = if valid_rev { rev_y_i as usize * stride } else { 0 };
                    let mut x = px0;
                    while x < px1 {
                        let o = x as usize * 4;
                        total += 1;
                        let pp = &prev[row_p + o..row_p + o + 4];
                        let np = &new[row_n + o..row_n + o + 4];
                        if px_near(pp, np) {
                            same_pos += 1;
                        }
                        if valid_fwd {
                            shifted_total += 1;
                            if !px_near(&prev[row_ps + o..row_ps + o + 4], np) {
                                diff_shifted += 1;
                            }
                        } else if valid_rev {
                            shifted_total += 1;
                            if !px_near(pp, &new[row_nr + o..row_nr + o + 4]) {
                                diff_shifted += 1;
                            }
                        }
                        x += 2;
                    }
                    y += 2;
                }

                let idx = row_base + tx;
                if total == 0 {
                    continue;
                }
                let is_same = same_pos * SAME_POS_DEN >= total * SAME_POS_NUM;
                if is_same {
                    self.same_streak[idx] = self.same_streak[idx].saturating_add(credit).min(MAX_SCORE);
                    if shifted_total > 0 && diff_shifted * DIFF_SHIFT_DEN >= shifted_total * DIFF_SHIFT_NUM {
                        self.static_scroll[idx] = self.static_scroll[idx].saturating_add(credit).min(MAX_SCORE);
                    }
                } else {
                    self.same_streak[idx] = 0;
                    if same_pos * 2 < total {
                        // 明显变为滚动内容：立刻归零释放掩码
                        self.static_scroll[idx] = 0;
                    } else {
                        self.static_scroll[idx] = self.static_scroll[idx].saturating_sub(decay);
                    }
                }
                // 部分静止标记：本块本身静止或含 >=12.5% 原位不动且与滚动失配的边缘/阴影像素，
                // 避免 1 块羽化误伤紧贴悬浮物外侧的纯洁净滚动内容。
                if self.same_streak[idx] >= CONFIRM_SCROLL_PX
                    || (same_pos * 8 >= total && shifted_total > 0 && diff_shifted * 8 >= shifted_total)
                {
                    partial_static[idx] = true;
                }
            }
        }

        // 1) 核心确认：要求累计滚动 >= 门槛且具备至少 1 个 4-邻域确认块（去孤立噪点）
        let raw_confirmed: Vec<bool> = self.static_scroll.iter().map(|&s| s >= CONFIRM_SCROLL_PX).collect();
        let mut core_count = 0usize;
        for ty in 0..self.gh {
            for tx in 0..self.gw {
                let idx = ty * self.gw + tx;
                if !raw_confirmed[idx] {
                    self.confirmed[idx] = false;
                    continue;
                }
                let has_neighbor = (tx > 0 && raw_confirmed[idx - 1])
                    || (tx + 1 < self.gw && raw_confirmed[idx + 1])
                    || (ty > 0 && raw_confirmed[idx - self.gw])
                    || (ty + 1 < self.gh && raw_confirmed[idx + self.gw]);
                self.confirmed[idx] = has_neighbor;
                if has_neighbor {
                    core_count += 1;
                }
            }
        }

        // 安全阀：如果超过 60% 有效内容区被标为静止，说明页面整体未有效滚动或存在大面积周期重复，放弃二维掩码。
        let active_tiles = self.gw.saturating_mul(ty1.saturating_sub(ty0));
        if active_tiles == 0 || core_count * 5 > active_tiles * 3 {
            self.confirmed.fill(false);
            self.heal_mask.fill(false);
            self.any_masked = false;
            return false;
        }

        // 2) 封闭内部补齐：悬浮卡片内的纯色空白区（same_streak 达标且三侧以上被确认块包围）
        let mut filled = self.confirmed.clone();
        if core_count > 0 {
            for ty in ty0..ty1 {
                for tx in 0..self.gw {
                    let idx = ty * self.gw + tx;
                    if filled[idx] || self.same_streak[idx] < CONFIRM_SCROLL_PX {
                        continue;
                    }
                    if self.bracketed_by_confirmed(tx, ty) {
                        filled[idx] = true;
                    }
                }
            }
        }

        // 3) 边缘柔和羽化：仅向同样含静止像素（如边框/圆角/投影）的邻块扩展，绝不覆盖紧邻的洁净滚动正文
        let mut next_mask = vec![false; self.gw * self.gh];
        let mut masked_count = 0usize;
        if core_count > 0 {
            for ty in ty0..ty1 {
                for tx in 0..self.gw {
                    let idx = ty * self.gw + tx;
                    if !filled[idx] {
                        continue;
                    }
                    let y_lo = ty.saturating_sub(1).max(ty0);
                    let y_hi = (ty + 1).min(ty1.saturating_sub(1));
                    let x_lo = tx.saturating_sub(1);
                    let x_hi = (tx + 1).min(self.gw.saturating_sub(1));
                    for ny in y_lo..=y_hi {
                        for nx in x_lo..=x_hi {
                            let nidx = ny * self.gw + nx;
                            if (nidx == idx || partial_static[nidx]) && !next_mask[nidx] {
                                next_mask[nidx] = true;
                                masked_count += 1;
                            }
                        }
                    }
                }
            }
        }

        if masked_count * 5 > active_tiles * 3 {
            self.heal_mask.fill(false);
            self.any_masked = false;
            return false;
        }

        for ty in ty0..ty1 {
            for tx in 0..self.gw {
                let idx = ty * self.gw + tx;
                if next_mask[idx] && !self.heal_mask[idx] {
                    self.newly_masked.push((tx, ty));
                }
            }
        }
        self.heal_mask = next_mask;
        self.any_masked = masked_count > 0;
        self.any_masked
    }

    /// 检查 `(tx, ty)` 是否在垂直方向（上+下）或水平方向（左+右）被 `confirmed` 块经由连续静止带紧密包围。
    /// 这样高大于单步位移的纯色悬浮卡片（仅上下边缘和文字触发 `diff_shifted`）其中部纯色区也能完整补齐，
    /// 而外部页面纯白留白因两侧无闭合 `confirmed` 端点绝不会被误标。
    fn bracketed_by_confirmed(&self, tx: usize, ty: usize) -> bool {
        let scan = |dx: isize, dy: isize| -> bool {
            let (mut x, mut y) = (tx as isize, ty as isize);
            for _ in 0..MAX_INTERIOR_GAP {
                x += dx;
                y += dy;
                if x < 0 || y < 0 || x as usize >= self.gw || y as usize >= self.gh {
                    return false;
                }
                let idx = y as usize * self.gw + x as usize;
                if self.confirmed[idx] {
                    return true;
                }
                if self.same_streak[idx] < CONFIRM_SCROLL_PX {
                    return false;
                }
            }
            false
        };
        (scan(0, -1) && scan(0, 1)) || (scan(-1, 0) && scan(1, 0))
    }

    /// 检查画布第 `y` 行在块列 `tx` 处的像素是否仍与当前静止帧 `frame` 位于视口行 `static_vy` 的像素高度一致。
    /// 用于首次确认静止块时判断早期帧写入画布的对应块是否沾上了悬浮物鬼影。
    pub(super) fn row_tile_matches_static(canvas_row: &[u8], frame: &[u8], w: u32, static_vy: u32, tx: usize) -> bool {
        let stride = w as usize * 4;
        let row_off = static_vy as usize * stride;
        if row_off + stride > frame.len() || canvas_row.len() < stride {
            return false;
        }
        let x0 = tx * TILE as usize;
        let x1 = ((tx + 1) * TILE as usize).min(w as usize);
        if x1 <= x0 {
            return false;
        }
        let mut total = 0u32;
        let mut matched = 0u32;
        for x in (x0..x1).step_by(2) {
            let o = x * 4;
            total += 1;
            if px_near(&canvas_row[o..o + 4], &frame[row_off + o..row_off + o + 4]) {
                matched += 1;
            }
        }
        total > 0 && matched * 5 >= total * 4
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_textured_page(w: u32, total_h: u32) -> Vec<u8> {
        let mut out = vec![0u8; (w * total_h * 4) as usize];
        for y in 0..total_h {
            let hr = y.wrapping_mul(2_654_435_761);
            for x in 0..w {
                let o = ((y * w + x) * 4) as usize;
                let h = hr ^ x.wrapping_mul(326_648_991);
                out[o] = ((h >> 8) & 0xff) as u8;
                out[o + 1] = ((h >> 16) & 0xff) as u8;
                out[o + 2] = ((h >> 24) & 0xff) as u8;
                out[o + 3] = 255;
            }
        }
        out
    }

    fn slice_view(page: &[u8], w: u32, y0: u32, h: u32) -> Vec<u8> {
        let s = w as usize * 4;
        page[y0 as usize * s..(y0 + h) as usize * s].to_vec()
    }

    fn stamp_fab(frame: &mut [u8], w: u32, x0: u32, y0: u32, fw: u32, fh: u32) {
        for y in y0..(y0 + fh) {
            for x in x0..(x0 + fw) {
                let o = ((y * w + x) * 4) as usize;
                // 边框 + 内部白底 + 中央符号
                let border = x == x0 || x + 1 == x0 + fw || y == y0 || y + 1 == y0 + fh;
                let icon = (x >= x0 + fw / 3 && x < x0 + fw * 2 / 3) && (y == y0 + fh / 2);
                let c = if border {
                    [40, 40, 40, 255]
                } else if icon {
                    [217, 119, 87, 255]
                } else {
                    [250, 248, 244, 255]
                };
                frame[o..o + 4].copy_from_slice(&c);
            }
        }
    }

    #[test]
    fn detects_floating_fab_with_margin_and_ignores_scrolling_content() {
        let (w, h) = (256u32, 200u32);
        let page = make_textured_page(w, 400);
        let mut f0 = slice_view(&page, w, 0, h);
        let mut f1 = slice_view(&page, w, 24, h);
        // 悬浮按钮位于右下角，离底边和右边各有 16px 留白
        stamp_fab(&mut f0, w, 192, 136, 48, 48);
        stamp_fab(&mut f1, w, 192, 136, 48, 48);

        let mut mask = StaticMask::new(w, h);
        assert!(mask.update(&f0, &f1, w, h, 24, 0, 0));
        // 按钮中心与四边均被掩码覆盖
        assert!(mask.is_masked_at_row((216 / TILE) as usize, 160));
        assert!(mask.is_masked_at_row((192 / TILE) as usize, 136));
        // 远离按钮的正常滚动正文不得被标记
        assert!(!mask.is_masked_at_row((40 / TILE) as usize, 40));
        assert!(!mask.is_masked_at_row((40 / TILE) as usize, 160));
    }

    #[test]
    fn ignores_pure_white_page_margins_and_vertical_scrolling_rules() {
        let (w, h) = (256u32, 200u32);
        let mut page = vec![255u8; (w * 400 * 4) as usize];
        // 一条贯穿整页的纵向引用竖线 + 右侧滚动正文
        for y in 0..400u32 {
            for x in 20..24u32 {
                let o = ((y * w + x) * 4) as usize;
                page[o..o + 4].copy_from_slice(&[120, 120, 120, 255]);
            }
            for x in 48..200u32 {
                let o = ((y * w + x) * 4) as usize;
                page[o..o + 4].copy_from_slice(&[(y & 0xff) as u8, ((y * 7) & 0xff) as u8, (x & 0xff) as u8, 255]);
            }
        }
        let f0 = slice_view(&page, w, 0, h);
        let f1 = slice_view(&page, w, 30, h);
        let mut mask = StaticMask::new(w, h);
        assert!(
            !mask.update(&f0, &f1, w, h, 30, 0, 0),
            "纯白留白与贯通纵向引用竖线不得误判为静止悬浮元素"
        );
    }

    #[test]
    fn releases_mask_when_temporary_popup_disappears() {
        let (w, h) = (256u32, 200u32);
        let page = make_textured_page(w, 500);
        let mut f0 = slice_view(&page, w, 0, h);
        let mut f1 = slice_view(&page, w, 24, h);
        let f2 = slice_view(&page, w, 48, h); // 弹窗消失
        stamp_fab(&mut f0, w, 192, 136, 48, 48);
        stamp_fab(&mut f1, w, 192, 136, 48, 48);

        let mut mask = StaticMask::new(w, h);
        assert!(mask.update(&f0, &f1, w, h, 24, 0, 0));
        assert!(mask.is_masked_at_row((216 / TILE) as usize, 160));

        mask.update(&f1, &f2, w, h, 24, 0, 0);
        assert!(
            !mask.is_masked_at_row((216 / TILE) as usize, 160),
            "临时悬浮弹窗消失后掩码应立即释放"
        );
    }
}
