// SPDX-License-Identifier: GPL-3.0-only
//! 固定页眉/页脚带、动态粘滞带与全高静态列检测（从 `stitch.rs` 拆出）。

use super::{Params, RowSig, Signs, sig_match};

/// 遮掉的列至少多宽（像素）：再窄就是噪点，不值得擦。
const MIN_STATIC_W: u32 = 8;
/// 静态列逐像素比对的单通道容差（过滤 1~2 LSB 渲染抖动与 HDR 色调映射噪点）。
const STATIC_COL_TOL: u8 = 8;

#[inline]
fn px_diff(a: &[u8], b: &[u8]) -> bool {
    a[0].abs_diff(b[0]) > STATIC_COL_TOL
        || a[1].abs_diff(b[1]) > STATIC_COL_TOL
        || a[2].abs_diff(b[2]) > STATIC_COL_TOL
        || a[3].abs_diff(b[3]) > STATIC_COL_TOL
}

/// 检测「滚动时不动」的列（左右两侧的粘滞侧栏、滚动条）：返回（起列, 止列, 填充色）。
///
/// 静止列在相同屏幕位置应保持一致，并且按已确认的滚动位移重叠比较时应不一致。
/// 纯色列不遮：白底正文里的白列、侧栏空白边材在后面段落里可能有宽图片/表格。
pub fn static_columns(
    prev: &[u8],
    new: &[u8],
    w: u32,
    h: u32,
    top: u32,
    bottom: u32,
    offset: i32,
) -> Vec<(u32, u32, [u8; 4])> {
    let stride = w as usize * 4;
    let y0 = top as usize;
    let y1 = h.saturating_sub(bottom) as usize;
    if w == 0 || y1 <= y0 || prev.len() < stride * h as usize || new.len() < stride * h as usize {
        return Vec::new();
    }
    let rows = y1 - y0;
    let shift = offset.unsigned_abs() as usize;
    if shift == 0 || shift >= rows {
        return Vec::new();
    }
    let (prev_start, new_start) = if offset > 0 { (y0 + shift, y0) } else { (y0, y0 + shift) };
    let overlap = rows - shift;
    let overlap_tolerance = (overlap / 50).max(2);
    let tol = (rows / 50).max(2);

    let mut changed = vec![0usize; w as usize];
    let mut varied = vec![false; w as usize];
    let mut seed = vec![[0u8; 4]; w as usize];
    for y in y0..y1 {
        let a = &prev[y * stride..(y + 1) * stride];
        let b = &new[y * stride..(y + 1) * stride];
        for (i, ch) in changed.iter_mut().enumerate() {
            let o = i * 4;
            if px_diff(&a[o..o + 4], &b[o..o + 4]) {
                *ch += 1;
            }
            if !varied[i] {
                let px = [b[o], b[o + 1], b[o + 2], b[o + 3]];
                if y == y0 {
                    seed[i] = px;
                } else if px_diff(&px, &seed[i]) {
                    varied[i] = true;
                }
            }
        }
    }

    let mut out: Vec<(u32, u32)> = Vec::new();
    let mut run: Option<u32> = None;
    for (x, ch) in changed.into_iter().enumerate() {
        let shifted_changes = || {
            let col = x * 4;
            (0..overlap)
                .filter(|y| {
                    let a = (prev_start + y) * stride + col;
                    let b = (new_start + y) * stride + col;
                    px_diff(&prev[a..a + 4], &new[b..b + 4])
                })
                .take(overlap_tolerance + 1)
                .count()
        };
        let static_only = ch <= tol && varied[x] && shifted_changes() > overlap_tolerance;
        let x = x as u32;
        if static_only {
            run.get_or_insert(x);
        } else if let Some(a) = run.take()
            && x - a >= MIN_STATIC_W
        {
            out.push((a, x));
        }
    }
    if let Some(a) = run
        && w - a >= MIN_STATIC_W
    {
        out.push((a, w));
    }

    // 遮得超过 60% 宽度说明不是「侧栏 + 正文」结构，放弃涂平（由移动通道定位继续保障拼接）。
    let masked: u32 = out.iter().map(|(a, b)| b - a).sum();
    if masked * 5 > w * 3 {
        return Vec::new();
    }
    out.into_iter()
        .map(|(a, b)| (a, b, run_color(new, w, y0, y1, a, b)))
        .collect()
}

/// 复核一个已锁定的静态列区间 `[a, b)` 在新滚动拍中是否仍然保持原位静止。
/// 当侧栏滚出视野、后续全宽图片/正文进入该列并随 `offset` 真正发生滚动时，返回 `false` 立即释放掩码。
#[allow(clippy::too_many_arguments)]
pub fn is_static_column_still_static(
    prev: &[u8],
    new: &[u8],
    w: u32,
    h: u32,
    top: u32,
    bottom: u32,
    offset: i32,
    a: u32,
    b: u32,
) -> bool {
    let stride = w as usize * 4;
    let y0 = top as usize;
    let y1 = h.saturating_sub(bottom) as usize;
    let shift = offset.unsigned_abs() as usize;
    let x0 = a.min(w) as usize;
    let x1 = b.min(w) as usize;
    if x1 <= x0 || y1 <= y0 || shift == 0 || shift >= (y1 - y0) {
        return true;
    }
    if prev.len() < stride * h as usize || new.len() < stride * h as usize {
        return true;
    }
    let overlap = y1 - y0 - shift;
    let (prev_start, new_start) = if offset > 0 { (y0 + shift, y0) } else { (y0, y0 + shift) };
    let step_y = (overlap / 32).max(1);
    let step_x = ((x1 - x0) / 16).max(1);
    let mut total = 0u32;
    let mut same_pos = 0u32;
    let mut shifted_match = 0u32;

    let mut dy = 0usize;
    while dy < overlap {
        let py_same = (new_start + dy) * stride;
        let py_shift = (prev_start + dy) * stride;
        let ny = (new_start + dy) * stride;
        let mut x = x0;
        while x < x1 {
            let o = x * 4;
            total += 1;
            let np = &new[ny + o..ny + o + 4];
            if !px_diff(&prev[py_same + o..py_same + o + 4], np) {
                same_pos += 1;
            }
            if !px_diff(&prev[py_shift + o..py_shift + o + 4], np) {
                shifted_match += 1;
            }
            x += step_x;
        }
        dy += step_y;
    }
    if total == 0 {
        return true;
    }
    let diff_pos = total - same_pos;
    // 若至少 25% 采样像素在原位发生了变化，且按滚动位移对齐的一致度明显优于原位一致度，说明该区域已恢复随页面滚动。
    !(diff_pos * 4 >= total && shifted_match > same_pos + total / 10)
}

/// 估算列区间的代表背景色：
/// 先按精确/量化颜色直方图（最多 32 桶）找出现次数最多的主底色，兼容抗锯齿文字侧栏；
/// 仅在颜色高度分散（照片/渐变侧栏）时回退相邻列中位采样，避免误取单像素边框/文字拉出彩杠。
fn run_color(data: &[u8], w: u32, y0: usize, y1: usize, a: u32, b: u32) -> [u8; 4] {
    const TRACK: usize = 32;
    let stride = w as usize * 4;
    let mut keys = [[0u8; 3]; TRACK];
    let mut sums = [[0u64; 3]; TRACK];
    let mut counts = [0u32; TRACK];
    let mut n = 0usize;
    let mut total = 0u32;

    let step_y = ((y1 - y0) / 120).max(1);
    let step_x = (((b - a) as usize) / 48).max(1);
    let mut y = y0;
    while y < y1 {
        let row = &data[y * stride..(y + 1) * stride];
        let mut x = a as usize;
        while x < b as usize {
            let o = x * 4;
            let r = row[o];
            let g = row[o + 1];
            let bl = row[o + 2];
            // 4-bit 量化合桶：抗锯齿彩边/轻噪点不打散底色主峰，同时求精确均值还原本色
            let q = [r >> 3, g >> 3, bl >> 3];
            total += 1;
            if let Some(i) = keys[..n].iter().position(|k| *k == q) {
                counts[i] += 1;
                sums[i][0] += u64::from(r);
                sums[i][1] += u64::from(g);
                sums[i][2] += u64::from(bl);
            } else if n < TRACK {
                keys[n] = q;
                counts[n] = 1;
                sums[n] = [u64::from(r), u64::from(g), u64::from(bl)];
                n += 1;
            }
            x += step_x;
        }
        y += step_y;
    }

    if n == 0 || total == 0 {
        return neighbor_color(data, w, y0, y1, a, b);
    }
    let mut best = 0;
    for i in 1..n {
        if counts[i] > counts[best] {
            best = i;
        }
    }
    // 主峰占比 >= 35% 即可信为侧栏底色
    if counts[best] * 20 >= total * 7 {
        let c = u64::from(counts[best]);
        [
            ((sums[best][0] + c / 2) / c) as u8,
            ((sums[best][1] + c / 2) / c) as u8,
            ((sums[best][2] + c / 2) / c) as u8,
            255,
        ]
    } else {
        neighbor_color(data, w, y0, y1, a, b)
    }
}

fn neighbor_color(data: &[u8], w: u32, y0: usize, y1: usize, a: u32, b: u32) -> [u8; 4] {
    let x = if b < w { b } else { a.saturating_sub(1) } as usize;
    let stride = w as usize * 4;
    let mut rs = Vec::with_capacity(9);
    let mut gs = Vec::with_capacity(9);
    let mut bs = Vec::with_capacity(9);
    let span = y1.saturating_sub(y0).max(1);
    for k in 0..9usize {
        let y = y0 + (span * k) / 9;
        let o = y * stride + x * 4;
        if let Some(px) = data.get(o..o + 4) {
            rs.push(px[0]);
            gs.push(px[1]);
            bs.push(px[2]);
        }
    }
    if rs.is_empty() {
        return [0, 0, 0, 255];
    }
    rs.sort_unstable();
    gs.sort_unstable();
    bs.sort_unstable();
    let mid = rs.len() / 2;
    [rs[mid], gs[mid], bs[mid], 255]
}

/// 判断检测出的固定带是否包含真实页眉/页脚内容：
/// 过滤掉纯白留白以及仅含单侧细竖边且无纵向变化的伪页眉。
pub(super) fn fixed_band_has_content(ps: &[RowSig], ns: &[RowSig], start: usize, end: usize) -> bool {
    let mut active_union = 0u16;
    let mut info_count = 0u32;
    for i in start..end {
        active_union |= ps[i].active | ns[i].active;
        if ps[i].info {
            info_count += 1;
        }
    }
    active_union != 0 && (info_count >= 2 || active_union.count_ones() >= 3)
}

/// 在 `[start, end)` 行范围内检测顶部与底部的静止带，剔除内侧纯白留白与伪页眉。
fn detect_fixed_bands(ps: &[RowSig], ns: &[RowSig], start: usize, end: usize, min_fixed: u32) -> (u32, u32) {
    if end <= start || ps.len() < end || ns.len() < end {
        return (0, 0);
    }
    let span = end - start;
    let mut top = 0usize;
    while top < span && sig_match(&ps[start + top], &ns[start + top]) {
        top += 1;
    }
    while top > 0 && ps[start + top - 1].active == 0 && ns[start + top - 1].active == 0 {
        top -= 1;
    }
    if (top as u32) < min_fixed || !fixed_band_has_content(ps, ns, start, start + top) {
        top = 0;
    }
    let mut bottom = 0usize;
    while bottom < span && sig_match(&ps[end - 1 - bottom], &ns[end - 1 - bottom]) {
        bottom += 1;
    }
    while bottom > 0 && ps[end - bottom].active == 0 && ns[end - bottom].active == 0 {
        bottom -= 1;
    }
    if bottom + top > span {
        bottom = span - top;
    }
    if (bottom as u32) < min_fixed || !fixed_band_has_content(ps, ns, end - bottom, end) {
        bottom = 0;
    }
    (top as u32, bottom as u32)
}

/// 用已确认的滚动位移 `offset` 对候选固定带 `(top, bottom)` 做内边界位移差分核验：
/// 若靠近正文内侧的行在按 `offset` 移位后同样与上一帧正文匹配，说明那几行只是缓动/低频正文而非真正固定栏，
/// 向外收缩剔除，彻底杜绝首拍小位移（如 3~5px）把上百行正文误锁成永久页眉/页脚。
pub fn verify_fixed_bands_by_shift(
    prev: &Signs,
    new: &Signs,
    h: u32,
    mut top: u32,
    mut bottom: u32,
    offset: i32,
    min_fixed: u32,
) -> (u32, u32) {
    let (ps, ns) = (prev.as_slice(), new.as_slice());
    let h_usize = h as usize;
    if offset == 0 || ps.len() < h_usize || ns.len() < h_usize {
        return (top, bottom);
    }

    // 从顶部固定带内边界向外回缩：只要该行按 offset 移位后也匹配，就不属于真正固定页眉
    while top > 0 {
        let y = (top - 1) as i64;
        let py = y + i64::from(offset);
        if py >= 0 && (py as usize) < h_usize && sig_match(&ps[py as usize], &ns[y as usize]) {
            top -= 1;
        } else {
            break;
        }
    }
    while top > 0 && ps[(top - 1) as usize].active == 0 && ns[(top - 1) as usize].active == 0 {
        top -= 1;
    }
    if top < min_fixed || !fixed_band_has_content(ps, ns, 0, top as usize) {
        top = 0;
    }

    // 从底部固定带内边界向外回缩
    while bottom > 0 {
        let y = (h - bottom) as i64;
        let py = y + i64::from(offset);
        if py >= 0 && (py as usize) < h_usize && sig_match(&ps[py as usize], &ns[y as usize]) {
            bottom -= 1;
        } else {
            break;
        }
    }
    while bottom > 0 && ps[(h - bottom) as usize].active == 0 && ns[(h - bottom) as usize].active == 0 {
        bottom -= 1;
    }
    if bottom < min_fixed || !fixed_band_has_content(ps, ns, (h - bottom) as usize, h_usize) {
        bottom = 0;
    }

    (top, bottom)
}

/// 检测帧顶部 / 底部的「固定区域」高度（页眉 / 页脚）。
pub fn fixed_regions(prev: &Signs, new: &Signs, h: u32, params: &Params) -> (u32, u32) {
    detect_fixed_bands(prev.as_slice(), new.as_slice(), 0, h as usize, params.min_fixed)
}

/// 在既有固定区 `[base_top, h - base_bottom)` 内侧检测相邻两帧新出现的动态粘滞带
/// （例如滚过首屏后吸顶的 `position: sticky` 导航栏或中途浮出的底栏）。
pub fn dynamic_fixed_regions(
    prev: &Signs,
    new: &Signs,
    h: u32,
    base_top: u32,
    base_bottom: u32,
    params: &Params,
) -> (u32, u32) {
    let start = base_top.min(h) as usize;
    let end = h.saturating_sub(base_bottom).max(base_top.min(h)) as usize;
    let (extra_top, extra_bottom) = detect_fixed_bands(prev.as_slice(), new.as_slice(), start, end, params.min_fixed);
    let cap = (h * 2) / 5;
    let eff_top = if extra_top > 0 && base_top.saturating_add(extra_top) <= cap {
        base_top + extra_top
    } else {
        base_top
    };
    let eff_bottom = if extra_bottom > 0 && base_bottom.saturating_add(extra_bottom) <= cap {
        base_bottom + extra_bottom
    } else {
        base_bottom
    };
    if eff_top.saturating_add(eff_bottom).saturating_add(8) > h {
        return (base_top, base_bottom);
    }
    (eff_top, eff_bottom)
}
