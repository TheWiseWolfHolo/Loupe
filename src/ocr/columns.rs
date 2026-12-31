// SPDX-License-Identifier: GPL-3.0-only
//! 空间版面几何：多栏纵沟切分、视觉行聚类与字符坐标命中计算。

use super::OcrLine;
use super::layout::CharPos;

/// 判断字符是否属于中日韩文字或竖排中文标点。
pub(super) fn is_cjk_char(c: char) -> bool {
    matches!(
        c as u32,
        0x3000..=0x303F
            | 0x3040..=0x30FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0xAC00..=0xD7AF
            | 0xFE10..=0xFE1F
    )
}

/// 判断单行是否为竖排 CJK 文本（细高长宽比 `height > width * 1.4` 且含 CJK 字符）。
pub(super) fn is_vertical_cjk_line(line: &OcrLine) -> bool {
    let w = (line.bbox[2] - line.bbox[0]).max(1.0);
    let h = (line.bbox[3] - line.bbox[1]).max(1.0);
    h > w * 1.4 && line.text.chars().any(is_cjk_char)
}

/// 判断一块检测行中是否以竖排 CJK 为主（严格过半）。
pub(super) fn is_vertical_cjk_block(lines: &[OcrLine], idxs: &[usize]) -> bool {
    if idxs.is_empty() {
        return false;
    }
    let vert = idxs.iter().filter(|&&i| is_vertical_cjk_line(&lines[i])).count();
    vert * 2 > idxs.len()
}

/// 返回文本行的有效四角顶点（有效凸四边形直接取 `quad`，退化四边形回退轴对齐 `bbox` 四角）。
pub(super) fn line_corners(line: &OcrLine) -> [[f32; 2]; 4] {
    if quad_signed_area2(line.quad).abs() > 1e-2 {
        line.quad
    } else {
        let [x0, y0, x1, y1] = line.bbox;
        [[x0, y0], [x1, y0], [x1, y1], [x0, y1]]
    }
}

/// 由四点框顶边 `quad[1] - quad[0]` 与底边 `quad[2] - quad[3]` 计算基线倾角（弧度，退化框返回 `0.0`）。
pub(super) fn quad_baseline_angle(line: &OcrLine) -> f32 {
    if quad_signed_area2(line.quad).abs() <= 1e-2 {
        return 0.0;
    }
    let q = line.quad;
    let tx = q[1][0] - q[0][0];
    let ty = q[1][1] - q[0][1];
    let bx = q[2][0] - q[3][0];
    let by = q[2][1] - q[3][1];
    let (dx, dy) = if tx * bx + ty * by >= 0.0 {
        (0.5 * (tx + bx), 0.5 * (ty + by))
    } else {
        (tx, ty)
    };
    if dx.hypot(dy) <= 1e-3 {
        return 0.0;
    }
    dy.atan2(dx)
}

/// 两个弧度角之间的无符号最小夹角（角度制 `0.0..=180.0`）。
pub(super) fn angle_diff_deg(a: f32, b: f32) -> f32 {
    let mut d = (a - b) % std::f32::consts::TAU;
    if d > std::f32::consts::PI {
        d -= std::f32::consts::TAU;
    } else if d < -std::f32::consts::PI {
        d += std::f32::consts::TAU;
    }
    d.abs().to_degrees()
}

/// 将文本行四角投影到基线法线 `(-sin θ, cos θ)` 上，返回 `(n_min, n_max)`。
pub(super) fn project_line_normal(line: &OcrLine, theta: f32) -> (f32, f32) {
    let (nx, ny) = (-theta.sin(), theta.cos());
    let mut lo = f32::INFINITY;
    let mut hi = f32::NEG_INFINITY;
    for [x, y] in line_corners(line) {
        let p = x * nx + y * ny;
        lo = lo.min(p);
        hi = hi.max(p);
    }
    (lo, hi)
}

/// 将文本行四角投影到基线切线 `(cos θ, sin θ)` 上，返回 `(u_min, u_max)`。
pub(super) fn project_line_tangent(line: &OcrLine, theta: f32) -> (f32, f32) {
    let (ux, uy) = (theta.cos(), theta.sin());
    let mut lo = f32::INFINITY;
    let mut hi = f32::NEG_INFINITY;
    for [x, y] in line_corners(line) {
        let p = x * ux + y * uy;
        lo = lo.min(p);
        hi = hi.max(p);
    }
    (lo, hi)
}

/// 两条投影区间重叠量与较短区间高度之比。
pub(super) fn normal_overlap_ratio(a: (f32, f32), b: (f32, f32)) -> f32 {
    let ov = (a.1.min(b.1) - a.0.max(b.0)).max(0.0);
    let min_h = (a.1 - a.0).min(b.1 - b.0).max(1.0);
    ov / min_h
}

/// 倾斜视觉行判定：基线夹角 `<= 20°` 且沿平均基线法线的投影重叠 `>= 50%`。
pub(super) fn same_tilted_row(a: &OcrLine, b: &OcrLine) -> bool {
    let aa = quad_baseline_angle(a);
    let ab = quad_baseline_angle(b);
    if angle_diff_deg(aa, ab) > 20.0 {
        return false;
    }
    let sx = aa.cos() + ab.cos();
    let sy = aa.sin() + ab.sin();
    let theta = if sx.hypot(sy) > 1e-4 { sy.atan2(sx) } else { aa };
    normal_overlap_ratio(project_line_normal(a, theta), project_line_normal(b, theta)) >= 0.50
}

fn median_baseline_angle(lines: &[OcrLine], idxs: &[usize]) -> f32 {
    if idxs.is_empty() {
        return 0.0;
    }
    let mut angles: Vec<f32> = idxs.iter().map(|&i| quad_baseline_angle(&lines[i])).collect();
    angles.sort_by(|a, b| a.total_cmp(b));
    angles[angles.len() / 2]
}

/// 递归纵沟切分：优先识别竖排 CJK 列（自右向左、列内自上而下）；
/// 横排/倾斜文本发现明显纵向空白沟时先排左栏再排右栏。
pub(super) fn order_columns(lines: &[OcrLine], idxs: &mut [usize], h_med: f32, depth: u8) -> Vec<usize> {
    if is_vertical_cjk_block(lines, idxs) {
        return order_vertical_cjk_columns(lines, idxs);
    }
    if idxs.len() <= 3 || depth >= 4 {
        return order_single_column(lines, idxs);
    }
    if let Some((mut left, mut right)) = split_vertical_gutter(lines, idxs, h_med) {
        let mut res = order_columns(lines, &mut left, h_med, depth + 1);
        res.extend(order_columns(lines, &mut right, h_med, depth + 1));
        return res;
    }
    // 跨栏全宽标题/页脚行会横跨中缝导致直接分栏失败：先按纵向剥离通栏行，仅在正文体存在分栏时分段排序
    let min_x = idxs.iter().map(|&i| lines[i].bbox[0]).fold(f32::INFINITY, f32::min);
    let max_x = idxs.iter().map(|&i| lines[i].bbox[2]).fold(f32::NEG_INFINITY, f32::max);
    let page_w = max_x - min_x;
    if page_w > h_med * 6.0 {
        let is_spanning = |i: usize| (lines[i].bbox[2] - lines[i].bbox[0]) >= page_w * 0.60;
        let span_count = idxs.iter().filter(|&&i| is_spanning(i)).count();
        if span_count > 0 && idxs.len() - span_count >= 4 {
            let mut by_y = idxs.to_vec();
            by_y.sort_by(|&a, &b| {
                let ya = (lines[a].bbox[1] + lines[a].bbox[3]) * 0.5;
                let yb = (lines[b].bbox[1] + lines[b].bbox[3]) * 0.5;
                ya.total_cmp(&yb)
                    .then_with(|| lines[a].bbox[0].total_cmp(&lines[b].bbox[0]))
            });
            let mut segments: Vec<(bool, Vec<usize>)> = Vec::new();
            for i in by_y {
                let sp = is_spanning(i);
                if let Some((last_sp, bucket)) = segments.last_mut()
                    && *last_sp == sp
                {
                    bucket.push(i);
                } else {
                    segments.push((sp, vec![i]));
                }
            }
            let any_body_splits = segments
                .iter()
                .any(|(sp, seg)| !sp && seg.len() >= 4 && split_vertical_gutter(lines, seg, h_med).is_some());
            if any_body_splits {
                let mut res = Vec::with_capacity(idxs.len());
                for (sp, mut seg) in segments {
                    if sp {
                        res.extend(order_single_column(lines, &seg));
                    } else {
                        res.extend(order_columns(lines, &mut seg, h_med, depth + 1));
                    }
                }
                return res;
            }
        }
    }
    order_single_column(lines, idxs)
}

/// 竖排 CJK 排序：按 X 区间重叠聚合成竖列，列间自右向左（`x` 降序），列内自上而下（`y` 升序）。
fn order_vertical_cjk_columns(lines: &[OcrLine], idxs: &[usize]) -> Vec<usize> {
    let mut sorted = idxs.to_vec();
    sorted.sort_by(|&a, &b| {
        let xa = (lines[a].bbox[0] + lines[a].bbox[2]) * 0.5;
        let xb = (lines[b].bbox[0] + lines[b].bbox[2]) * 0.5;
        xb.total_cmp(&xa)
            .then_with(|| lines[a].bbox[1].total_cmp(&lines[b].bbox[1]))
    });

    let mut cols: Vec<(f32, f32, Vec<usize>)> = Vec::new();
    for idx in sorted {
        let [x0, _, x1, _] = lines[idx].bbox;
        let mut best_col: Option<(usize, f32)> = None;
        for (ci, col) in cols.iter().enumerate() {
            let ratio = normal_overlap_ratio((col.0, col.1), (x0, x1));
            if ratio >= 0.45 && best_col.is_none_or(|(_, br)| ratio > br) {
                best_col = Some((ci, ratio));
            }
        }
        if let Some((ci, _)) = best_col {
            cols[ci].0 = cols[ci].0.min(x0);
            cols[ci].1 = cols[ci].1.max(x1);
            cols[ci].2.push(idx);
        } else {
            cols.push((x0, x1, vec![idx]));
        }
    }

    // 竖排阅读顺序：列自右向左（中心 x 降序）
    cols.sort_by(|a, b| {
        let ca = (a.0 + a.1) * 0.5;
        let cb = (b.0 + b.1) * 0.5;
        cb.total_cmp(&ca)
    });

    let mut out = Vec::with_capacity(idxs.len());
    for (_, _, mut col) in cols {
        // 同列内自上而下（y0 升序）
        col.sort_by(|&a, &b| {
            lines[a].bbox[1]
                .total_cmp(&lines[b].bbox[1])
                .then_with(|| lines[b].bbox[0].total_cmp(&lines[a].bbox[0]))
        });
        out.extend(col);
    }
    out
}

/// 在区间中寻找最优纵向空白沟：两侧各有至少 2 行、垂直区间重叠且空白沟宽 >= max(1.8*h_med, 28px)。
fn split_vertical_gutter(lines: &[OcrLine], idxs: &[usize], h_med: f32) -> Option<(Vec<usize>, Vec<usize>)> {
    let mut xs: Vec<(f32, f32, usize)> = idxs.iter().map(|&i| (lines[i].bbox[0], lines[i].bbox[2], i)).collect();
    xs.sort_by(|a, b| a.0.total_cmp(&b.0));

    let min_gap = (h_med * 1.8).max(28.0);
    let mut best_gap = min_gap;
    let mut best_split: Option<f32> = None;

    let mut max_right = xs[0].1;
    for k in 1..xs.len() {
        let next_left = xs[k].0;
        let gap = next_left - max_right;
        if gap >= best_gap && k >= 2 && (xs.len() - k) >= 2 {
            let (ly0, ly1) = y_span(lines, &xs[..k]);
            let (ry0, ry1) = y_span(lines, &xs[k..]);
            let overlap = ly1.min(ry1) - ly0.max(ry0);
            if overlap >= h_med * 1.4 {
                best_gap = gap;
                best_split = Some((max_right + next_left) * 0.5);
            }
        }
        max_right = max_right.max(xs[k].1);
    }

    let split_x = best_split?;
    let mut left = Vec::new();
    let mut right = Vec::new();
    for &i in idxs {
        let cx = (lines[i].bbox[0] + lines[i].bbox[2]) * 0.5;
        if cx < split_x {
            left.push(i);
        } else {
            right.push(i);
        }
    }
    (left.len() >= 2 && right.len() >= 2).then_some((left, right))
}

fn y_span(lines: &[OcrLine], slice: &[(f32, f32, usize)]) -> (f32, f32) {
    let mut y0 = f32::INFINITY;
    let mut y1 = f32::NEG_INFINITY;
    for &(_, _, i) in slice {
        y0 = y0.min(lines[i].bbox[1]);
        y1 = y1.max(lines[i].bbox[3]);
    }
    (y0, y1)
}

struct TiltedRow {
    indices: Vec<usize>,
    sum_cos: f32,
    sum_sin: f32,
}

impl TiltedRow {
    fn mean_angle(&self) -> f32 {
        self.sum_sin.atan2(self.sum_cos)
    }

    fn normal_span(&self, lines: &[OcrLine], theta: f32) -> (f32, f32) {
        let mut lo = f32::INFINITY;
        let mut hi = f32::NEG_INFINITY;
        for &i in &self.indices {
            let (a, b) = project_line_normal(&lines[i], theta);
            lo = lo.min(a);
            hi = hi.max(b);
        }
        (lo, hi)
    }
}

/// 单栏内按倾斜感知视觉行聚类（基线夹角 `<= 20°` 且基线法线投影重叠 `>= 50%` 归同行），
/// 行间沿法线从上到下、同行内沿基线切线从左到右排序。
fn order_single_column(lines: &[OcrLine], idxs: &[usize]) -> Vec<usize> {
    if idxs.is_empty() {
        return Vec::new();
    }
    let block_theta = median_baseline_angle(lines, idxs);
    let mut sorted = idxs.to_vec();
    sorted.sort_by(|&a, &b| {
        let na = project_line_normal(&lines[a], block_theta);
        let nb = project_line_normal(&lines[b], block_theta);
        let ca = (na.0 + na.1) * 0.5;
        let cb = (nb.0 + nb.1) * 0.5;
        let ua = project_line_tangent(&lines[a], block_theta).0;
        let ub = project_line_tangent(&lines[b], block_theta).0;
        ca.total_cmp(&cb).then_with(|| ua.total_cmp(&ub))
    });

    let mut rows: Vec<TiltedRow> = Vec::new();
    for idx in sorted {
        let ang = quad_baseline_angle(&lines[idx]);
        let mut best: Option<(usize, f32)> = None;
        for (ri, row) in rows.iter().enumerate() {
            let r_ang = row.mean_angle();
            if angle_diff_deg(ang, r_ang) > 20.0 {
                continue;
            }
            let shared_cos = row.sum_cos + ang.cos();
            let shared_sin = row.sum_sin + ang.sin();
            let shared_theta = if shared_cos.hypot(shared_sin) > 1e-4 {
                shared_sin.atan2(shared_cos)
            } else {
                r_ang
            };
            let row_n = row.normal_span(lines, shared_theta);
            let line_n = project_line_normal(&lines[idx], shared_theta);
            let ratio = normal_overlap_ratio(row_n, line_n);
            if ratio >= 0.50 && best.is_none_or(|(_, br)| ratio > br) {
                best = Some((ri, ratio));
            }
        }
        if let Some((ri, _)) = best {
            rows[ri].indices.push(idx);
            rows[ri].sum_cos += ang.cos();
            rows[ri].sum_sin += ang.sin();
        } else {
            rows.push(TiltedRow {
                indices: vec![idx],
                sum_cos: ang.cos(),
                sum_sin: ang.sin(),
            });
        }
    }

    rows.sort_by(|a, b| {
        let na = a.normal_span(lines, block_theta);
        let nb = b.normal_span(lines, block_theta);
        ((na.0 + na.1) * 0.5).total_cmp(&((nb.0 + nb.1) * 0.5))
    });

    let mut out = Vec::with_capacity(idxs.len());
    for mut row in rows {
        let row_theta = row.mean_angle();
        row.indices.sort_by(|&a, &b| {
            project_line_tangent(&lines[a], row_theta)
                .0
                .total_cmp(&project_line_tangent(&lines[b], row_theta).0)
        });
        out.extend(row.indices);
    }
    out
}

/// 标记相邻行是否属于同一视觉行（横排与倾斜片段共用 20° + 50% 法线投影判据；竖排 CJK 跳过横行拼接）。
pub(super) fn annotate_visual_rows(lines: &mut [OcrLine]) {
    let all: Vec<usize> = (0..lines.len()).collect();
    if is_vertical_cjk_block(lines, &all) {
        return;
    }
    for i in 1..lines.len() {
        if same_tilted_row(&lines[i - 1], &lines[i]) {
            let a1 = quad_baseline_angle(&lines[i - 1]);
            let a2 = quad_baseline_angle(&lines[i]);
            let sx = a1.cos() + a2.cos();
            let sy = a1.sin() + a2.sin();
            let theta = if sx.hypot(sy) > 1e-4 { sy.atan2(sx) } else { a1 };
            let (pu0, pu1) = project_line_tangent(&lines[i - 1], theta);
            let (cu0, _) = project_line_tangent(&lines[i], theta);
            if cu0 >= pu0 {
                lines[i].same_row_as_prev = true;
                lines[i].row_gap_px = (cu0 - pu1).max(0.0);
            }
        }
    }
}

/// 页面稳健行距统计默认中位数（无有效邻接样本时的兜底值，单位：像素）。
const ROBUST_GAP_DEFAULT_MEDIAN: f32 = 32.0;
/// 页面稳健行距统计 MAD 下限（防止齐整版面 MAD=0 导致除零或 z-score 失真）。
const ROBUST_GAP_MAD_FLOOR: f32 = 8.0;
/// 邻行判定所需的最小正交投影重叠率（`inter / min(span_a, span_b) > 0.1`）。
const NEIGHBOR_ORTHO_OVERLAP_MIN: f32 = 0.1;

/// 页面级稳健行距统计（中位数 + 截断下限后的 MAD），用于构造尺度自适应的行距 z-score。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RobustGapStats {
    pub median_gap: f32,
    pub mad_gap: f32,
}

impl RobustGapStats {
    /// 计算间距相对页面稳健中位数与 MAD 的标准分（z-score）。
    pub(crate) fn gap_zscore(&self, gap: f32) -> f32 {
        (gap.abs() - self.median_gap) / self.mad_gap.max(1e-6)
    }
}

/// 计算两段一维区间的重叠量与较短区间长度之比（`inter / min(span_a, span_b)`）。
fn span_overlap_ratio(a: (f32, f32), b: (f32, f32)) -> f32 {
    let min_span = (a.1 - a.0).min(b.1 - b.0);
    if min_span <= 1e-6 {
        return 0.0;
    }
    let inter = (a.1.min(b.1) - a.0.max(b.0)).max(0.0);
    inter / min_span
}

type Span = (f32, f32);
type LinePairFrame = (Span, Span, Span, Span, bool);

/// 构造两行共享的阅读轴与正交轴投影区间（横排倾斜 `<= 20°` 沿公共基线投影，竖排沿右向左列序）。
/// 返回 `(axis_a, axis_b, ortho_a, ortho_b, same_peer)`，其中 `axis_*` 沿阅读推进方向单调递增。
fn line_pair_frame(a: &OcrLine, b: &OcrLine, is_vertical: bool) -> LinePairFrame {
    if is_vertical {
        let same_col = span_overlap_ratio((a.bbox[0], a.bbox[2]), (b.bbox[0], b.bbox[2])) >= 0.45;
        (
            (-a.bbox[2], -a.bbox[0]),
            (-b.bbox[2], -b.bbox[0]),
            (a.bbox[1], a.bbox[3]),
            (b.bbox[1], b.bbox[3]),
            same_col,
        )
    } else {
        let aa = quad_baseline_angle(a);
        let ab = quad_baseline_angle(b);
        if angle_diff_deg(aa, ab) <= 20.0 {
            let sx = aa.cos() + ab.cos();
            let sy = aa.sin() + ab.sin();
            let theta = if sx.hypot(sy) > 1e-4 { sy.atan2(sx) } else { aa };
            if theta.abs().to_degrees() > 2.0 {
                let na = project_line_normal(a, theta);
                let nb = project_line_normal(b, theta);
                let ua = project_line_tangent(a, theta);
                let ub = project_line_tangent(b, theta);
                let same_row = normal_overlap_ratio(na, nb) >= 0.50;
                return (na, nb, ua, ub, same_row);
            }
        }
        let na = (a.bbox[1], a.bbox[3]);
        let nb = (b.bbox[1], b.bbox[3]);
        let ua = (a.bbox[0], a.bbox[2]);
        let ub = (b.bbox[0], b.bbox[2]);
        let same_row = normal_overlap_ratio(na, nb) >= 0.50;
        (na, nb, ua, ub, same_row)
    }
}

/// 计算两行沿阅读轴正交方向的投影重叠比例（`inter / min(span_a, span_b)`）。
pub(super) fn ortho_overlap_ratio(a: &OcrLine, b: &OcrLine, is_vertical: bool) -> f32 {
    let (_, _, oa, ob, _) = line_pair_frame(a, b, is_vertical);
    span_overlap_ratio(oa, ob)
}

/// 查找 `lines[idx]` 沿阅读轴方向（`forward = true` 向后/下/左，`false` 向前/上/右）的最近有效邻行。
fn nearest_neighbor(lines: &[OcrLine], idx: usize, is_vertical: bool, forward: bool) -> Option<(usize, f32)> {
    if idx >= lines.len() || lines.len() < 2 {
        return None;
    }
    let cur = &lines[idx];
    // (neighbor_idx, clamped_gap, ortho_overlap, ortho_center_dist, axis_center_dist)
    let mut best: Option<(usize, f32, f32, f32, f32)> = None;

    for (j, cand) in lines.iter().enumerate() {
        if j == idx {
            continue;
        }
        let (ax_cur, ax_cand, or_cur, or_cand, same_peer) = line_pair_frame(cur, cand, is_vertical);
        if same_peer {
            continue;
        }
        let ortho_ov = span_overlap_ratio(or_cur, or_cand);
        if ortho_ov <= NEIGHBOR_ORTHO_OVERLAP_MIN {
            continue;
        }
        let c_cur = (ax_cur.0 + ax_cur.1) * 0.5;
        let c_cand = (ax_cand.0 + ax_cand.1) * 0.5;
        let raw_gap = if forward {
            if c_cand <= c_cur {
                continue;
            }
            ax_cand.0 - ax_cur.1
        } else {
            if c_cand >= c_cur {
                continue;
            }
            ax_cur.0 - ax_cand.1
        };
        let min_axis_span = (ax_cur.1 - ax_cur.0).min(ax_cand.1 - ax_cand.0).max(1.0);
        if raw_gap < -0.4 * min_axis_span {
            continue;
        }
        let rank_gap = raw_gap.max(0.0);
        let ortho_dist = ((or_cur.0 + or_cur.1) - (or_cand.0 + or_cand.1)).abs() * 0.5;
        let axis_dist = (c_cand - c_cur).abs();

        let better = match best {
            None => true,
            Some((_, b_gap, b_ov, b_odist, b_adist)) => {
                if (rank_gap - b_gap).abs() > 1e-3 {
                    rank_gap < b_gap
                } else if (ortho_ov - b_ov).abs() > 1e-3 {
                    ortho_ov > b_ov
                } else if (ortho_dist - b_odist).abs() > 1e-3 {
                    ortho_dist < b_odist
                } else {
                    axis_dist < b_adist
                }
            }
        };
        if better {
            best = Some((j, rank_gap, ortho_ov, ortho_dist, axis_dist));
        }
    }

    best.map(|(j, gap, _, _, _)| (j, gap))
}

fn median_f32(vals: &mut [f32]) -> f32 {
    vals.sort_by(|a, b| a.total_cmp(b));
    let mid = vals.len() / 2;
    if vals.len() % 2 == 1 {
        vals[mid]
    } else {
        0.5 * (vals[mid - 1] + vals[mid])
    }
}

/// 统计页面中存在有效前向邻行的间距样本数量（供段落判定区分短片段与完整页面）。
pub(super) fn count_forward_gap_samples(lines: &[OcrLine], is_vertical: bool) -> usize {
    if lines.len() < 4 {
        return 0;
    }
    (0..lines.len())
        .filter(|&i| nearest_neighbor(lines, i, is_vertical, true).is_some())
        .count()
}

/// 计算页面级稳健行距统计（正交重叠 `> 0.1`，空样本回退中位数 `32.0`，MAD 下限 `8.0`）。
pub(crate) fn compute_robust_gap_stats(lines: &[OcrLine], is_vertical: bool) -> RobustGapStats {
    let mut gaps: Vec<f32> = Vec::with_capacity(lines.len());
    for i in 0..lines.len() {
        if let Some((_, gap)) = nearest_neighbor(lines, i, is_vertical, true) {
            gaps.push(gap);
        }
    }
    if gaps.is_empty() {
        return RobustGapStats {
            median_gap: ROBUST_GAP_DEFAULT_MEDIAN,
            mad_gap: ROBUST_GAP_MAD_FLOOR,
        };
    }
    let median_gap = median_f32(&mut gaps);
    let mut abs_devs: Vec<f32> = gaps.iter().map(|&g| (g - median_gap).abs()).collect();
    let mad_gap = median_f32(&mut abs_devs).max(ROBUST_GAP_MAD_FLOOR);
    RobustGapStats { median_gap, mad_gap }
}

/// 判断 `b` 是否为 `a` 的最近前向邻行且 `a` 同时为 `b` 的最近后向邻行（互为最近邻）。
pub(crate) fn is_mutual_nearest_neighbor(lines: &[OcrLine], a: usize, b: usize, is_vertical: bool) -> bool {
    if a == b || a >= lines.len() || b >= lines.len() {
        return false;
    }
    matches!(nearest_neighbor(lines, a, is_vertical, true), Some((nf, _)) if nf == b)
        && matches!(nearest_neighbor(lines, b, is_vertical, false), Some((nb, _)) if nb == a)
}

/// 计算两行高度的尺度无关对数比 `|ln(max(h_a, h_b) / min(h_a, h_b))|`；任一高度 `<= 1e-6` 时返回 `0.0`。
pub(crate) fn log_height_ratio(h_a: f32, h_b: f32) -> f32 {
    let lo = h_a.min(h_b);
    if lo <= 1e-6 {
        return 0.0;
    }
    (h_a.max(h_b) / lo).ln().abs()
}

pub(super) fn median_line_height(lines: &[OcrLine]) -> f32 {
    let mut hs: Vec<f32> = lines
        .iter()
        .map(|l| {
            let theta = quad_baseline_angle(l);
            let (n0, n1) = project_line_normal(l, theta);
            (n1 - n0).max(4.0)
        })
        .collect();
    hs.sort_by(|a, b| a.total_cmp(b));
    hs[hs.len() / 2]
}

pub(super) fn to_image(x: i32, y: i32, origin: (f32, f32), scale: f32) -> (f32, f32) {
    let s = scale.max(0.05);
    ((x as f32 - origin.0) / s, (y as f32 - origin.1) / s)
}

/// 计算四边形 2 倍有向面积（用于区分顺/逆时针顶点序并剔除退化四边形）。
fn quad_signed_area2(q: [[f32; 2]; 4]) -> f32 {
    let mut area2 = 0.0f32;
    for i in 0..4 {
        let a = q[i];
        let b = q[(i + 1) % 4];
        area2 += a[0] * b[1] - b[0] * a[1];
    }
    area2
}

/// 判断点 `(px, py)` 是否落在凸四边形 `q` 内部或边上（兼容顺/逆时针顶点序，退化四边形返回 false）。
pub(crate) fn point_in_quad(px: f32, py: f32, q: [[f32; 2]; 4]) -> bool {
    let area2 = quad_signed_area2(q);
    if area2.abs() <= 1e-2 {
        return false;
    }
    let sign = area2.signum();
    for i in 0..4 {
        let a = q[i];
        let b = q[(i + 1) % 4];
        let cross = (b[0] - a[0]) * (py - a[1]) - (b[1] - a[1]) * (px - a[0]);
        if cross * sign < -1e-4 {
            return false;
        }
    }
    true
}

/// 判断点 `(px, py)` 是否落在向外按法线扩宽 `pad` 像素的凸四边形内（倾斜行不向空角膨胀）。
fn point_in_quad_padded(px: f32, py: f32, q: [[f32; 2]; 4], pad: f32) -> bool {
    let area2 = quad_signed_area2(q);
    if area2.abs() <= 1e-2 {
        return false;
    }
    let sign = area2.signum();
    for i in 0..4 {
        let a = q[i];
        let b = q[(i + 1) % 4];
        let dx = b[0] - a[0];
        let dy = b[1] - a[1];
        let len = dx.hypot(dy);
        if len <= 1e-4 {
            continue;
        }
        let cross = dx * (py - a[1]) - dy * (px - a[0]);
        if cross * sign < -pad * len {
            return false;
        }
    }
    true
}

pub(super) fn hit_line_index(lines: &[OcrLine], ix: f32, iy: f32) -> Option<usize> {
    // 1) 优先精确命中凸四点框 `quad`，避免倾斜行的大号轴对齐 `bbox` 抢走邻行或空白区命中
    if let Some(idx) = lines.iter().position(|l| point_in_quad(ix, iy, l.quad)) {
        return Some(idx);
    }
    // 2) 回退到紧凑边沿容差（按行高受控封顶，避免小贴图行框过大误吸拖选）：
    // 有效四点框沿真实四边法线微扩；退化四点框回退紧致 `bbox`。
    let mut best: Option<(usize, f32)> = None;
    for (i, l) in lines.iter().enumerate() {
        let h = (l.bbox[3] - l.bbox[1]).max(1.0);
        let pad = (h * 0.15).clamp(1.0, 2.5);
        let in_tight_bbox =
            ix >= l.bbox[0] - pad && ix <= l.bbox[2] + pad && iy >= l.bbox[1] - pad && iy <= l.bbox[3] + pad;
        if !in_tight_bbox {
            continue;
        }
        let hit = if quad_signed_area2(l.quad).abs() > 1e-2 {
            point_in_quad_padded(ix, iy, l.quad, pad)
        } else {
            true
        };
        if hit {
            let d = dist_to_bbox(ix, iy, l.bbox);
            if best.is_none_or(|(_, bd)| d < bd) {
                best = Some((i, d));
            }
        }
    }
    best.map(|(i, _)| i)
}

/// 查找最接近 `(ix, iy)` 的字符边界（拖拽跨行空白时平滑吸附，手感对齐浏览器/PixPin）。
pub(super) fn nearest_char_pos(lines: &[OcrLine], ix: f32, iy: f32) -> Option<CharPos> {
    if lines.is_empty() {
        return None;
    }
    let li = hit_line_index(lines, ix, iy).unwrap_or_else(|| {
        lines
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| dist_to_bbox(ix, iy, a.bbox).total_cmp(&dist_to_bbox(ix, iy, b.bbox)))
            .map(|(i, _)| i)
            .unwrap_or(0)
    });
    let line = &lines[li];
    if line.chars.is_empty() {
        return Some(CharPos { line: li, ch: 0 });
    }
    if is_vertical_cjk_line(line) {
        for (ci, ch) in line.chars.iter().enumerate() {
            let mid = (ch.rect[1] + ch.rect[3]) * 0.5;
            if iy < mid {
                return Some(CharPos { line: li, ch: ci });
            }
        }
        return Some(CharPos {
            line: li,
            ch: line.chars.len(),
        });
    }
    for (ci, ch) in line.chars.iter().enumerate() {
        let mid = (ch.rect[0] + ch.rect[2]) * 0.5;
        if ix < mid {
            return Some(CharPos { line: li, ch: ci });
        }
    }
    Some(CharPos {
        line: li,
        ch: line.chars.len(),
    })
}

fn dist_to_bbox(x: f32, y: f32, b: [f32; 4]) -> f32 {
    let dx = (b[0] - x).max(0.0).max(x - b[2]);
    let dy = (b[1] - y).max(0.0).max(y - b[3]);
    dx * dx + (dy * 2.2) * (dy * 2.2)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ocr::rapid::build_char_boxes_weighted;

    fn mk_quad_line(text: &str, quad: [[f32; 2]; 4], bbox: [f32; 4]) -> OcrLine {
        OcrLine {
            text: text.into(),
            quad,
            bbox,
            chars: build_char_boxes_weighted(text, bbox),
            score: 0.99,
            same_row_as_prev: false,
            row_gap_px: 0.0,
            paragraph: 0,
        }
    }

    #[test]
    fn hit_line_prefers_exact_convex_quad_over_oversized_tilted_bbox() {
        // 行 0 是一条从左上 (0, 0) 斜向右下 (100, 60) 的倾斜行，轴对齐 bbox 覆盖了右上空角 (80, 6)
        let tilted = mk_quad_line(
            "tilted",
            [[0.0, 0.0], [100.0, 50.0], [92.0, 66.0], [-8.0, 16.0]],
            [-8.0, 0.0, 100.0, 66.0],
        );
        // 行 1 位于右上角水平区域，正好落在行 0 大号 bbox 内
        let top_right = mk_quad_line(
            "right",
            [[65.0, 2.0], [115.0, 2.0], [115.0, 18.0], [65.0, 18.0]],
            [65.0, 2.0, 115.0, 18.0],
        );
        let lines = vec![tilted, top_right];

        // 命中行 1 的精确 quad，不被排在前面的行 0 大 bbox 抢走
        assert_eq!(hit_line_index(&lines, 80.0, 10.0), Some(1));
        // 命中行 0 倾斜正文中心
        assert_eq!(hit_line_index(&lines, 46.0, 33.0), Some(0));
        // 落在行 0 bbox 的左下空角 (5, 55)，既不在任何 quad 内也不在法线容差内 -> None（不误吞贴图拖拽）
        assert_eq!(hit_line_index(&lines, 5.0, 55.0), None);
    }

    #[test]
    fn hit_line_falls_back_to_tight_bbox_for_degenerate_quad_and_caps_margin() {
        // 小贴图上的矮行（高 10px，受控容差仅 1.5px）
        let small = mk_quad_line("tiny", [[0.0, 0.0]; 4], [20.0, 20.0, 60.0, 30.0]);
        let lines = vec![small];
        assert_eq!(hit_line_index(&lines, 40.0, 25.0), Some(0));
        assert_eq!(hit_line_index(&lines, 40.0, 31.0), Some(0));
        // 距离底边 3.5px 超出受控紧致容差（旧版固定 4px 会误命中）
        assert_eq!(hit_line_index(&lines, 40.0, 33.5), None);
    }

    fn mk_box_line(text: &str, x0: f32, y0: f32, x1: f32, y1: f32) -> OcrLine {
        mk_quad_line(text, [[x0, y0], [x1, y0], [x1, y1], [x0, y1]], [x0, y0, x1, y1])
    }

    #[test]
    fn robust_gap_stats_computes_exact_median_mad_floor_fallback_and_overlap_filter() {
        // 1) 空行集与单行回退默认中位数 32.0、MAD 下限 8.0
        let empty = compute_robust_gap_stats(&[], false);
        assert_eq!(empty.median_gap, 32.0);
        assert_eq!(empty.mad_gap, 8.0);
        let single = compute_robust_gap_stats(&[mk_box_line("only", 20.0, 20.0, 120.0, 40.0)], false);
        assert_eq!(single.median_gap, 32.0);
        assert_eq!(single.mad_gap, 8.0);

        // 2) 正交投影重叠率恰好等于 0.10（未严格大于 0.1）被过滤，同样触发回退
        let exact_boundary = vec![
            mk_box_line("left", 0.0, 0.0, 100.0, 20.0),
            mk_box_line("right", 90.0, 32.0, 190.0, 52.0),
        ];
        let boundary_stats = compute_robust_gap_stats(&exact_boundary, false);
        assert_eq!(boundary_stats.median_gap, 32.0);
        assert_eq!(boundary_stats.mad_gap, 8.0);

        // 3) 重叠率 0.15 > 0.1 纳入样本，且齐整行距 MAD=0 截断到下限 8.0
        let over_boundary = vec![
            mk_box_line("a", 0.0, 0.0, 100.0, 20.0),
            mk_box_line("b", 85.0, 32.0, 185.0, 52.0),
        ];
        let over_stats = compute_robust_gap_stats(&over_boundary, false);
        assert!((over_stats.median_gap - 12.0).abs() < 1e-4);
        assert_eq!(over_stats.mad_gap, 8.0);

        // 4) 精确中位数与大于 8.0 的 MAD：5 个前向间距 [10, 10, 30, 50, 50] -> median = 30, mad = 20
        let varied = vec![
            mk_box_line("l0", 20.0, 0.0, 220.0, 20.0),
            mk_box_line("l1", 20.0, 30.0, 220.0, 50.0),   // gap 10
            mk_box_line("l2", 20.0, 60.0, 220.0, 80.0),   // gap 10
            mk_box_line("l3", 20.0, 110.0, 220.0, 130.0), // gap 30
            mk_box_line("l4", 20.0, 180.0, 220.0, 200.0), // gap 50
            mk_box_line("l5", 20.0, 250.0, 220.0, 270.0), // gap 50
        ];
        let stats = compute_robust_gap_stats(&varied, false);
        assert!((stats.median_gap - 30.0).abs() < 1e-4);
        assert!((stats.mad_gap - 20.0).abs() < 1e-4);
        assert!((stats.gap_zscore(50.0) - 1.0).abs() < 1e-4);
        assert!((stats.gap_zscore(10.0) - (-1.0)).abs() < 1e-4);
        assert!((stats.gap_zscore(-50.0) - 1.0).abs() < 1e-4);

        // 5) 同视觉行同伴被排除，不会引入虚假 0 间距
        let same_row_only = vec![
            mk_box_line("col1", 20.0, 20.0, 120.0, 40.0),
            mk_box_line("col2", 140.0, 20.0, 240.0, 40.0),
        ];
        let peer_stats = compute_robust_gap_stats(&same_row_only, false);
        assert_eq!(peer_stats.median_gap, 32.0);
        assert_eq!(peer_stats.mad_gap, 8.0);

        // 6) 竖排 CJK 沿右向左列间距统计（每列间距 56px）
        let vertical_cols = vec![
            mk_box_line("春眠不觉晓", 240.0, 20.0, 264.0, 110.0),
            mk_box_line("唐代五绝篇", 240.0, 120.0, 264.0, 210.0),
            mk_box_line("孟浩然诗作", 160.0, 20.0, 184.0, 110.0),
            mk_box_line("处处闻啼鸟", 160.0, 120.0, 184.0, 210.0),
            mk_box_line("夜来风雨声", 80.0, 20.0, 104.0, 110.0),
        ];
        let vstats = compute_robust_gap_stats(&vertical_cols, true);
        assert!((vstats.median_gap - 56.0).abs() < 1e-4);
        assert_eq!(vstats.mad_gap, 8.0);
    }

    #[test]
    fn mutual_nearest_neighbor_accepts_stacked_lines_and_rejects_sidebar_jumps() {
        let lines = vec![
            mk_box_line("body0", 20.0, 20.0, 240.0, 36.0),
            mk_box_line("body1", 20.0, 44.0, 240.0, 60.0),
            mk_box_line("body2", 20.0, 68.0, 240.0, 84.0),
            mk_box_line("side0", 300.0, 24.0, 380.0, 40.0),
            mk_box_line("side1", 300.0, 48.0, 380.0, 64.0),
        ];
        // 同栏连续堆叠行互为最近邻
        assert!(is_mutual_nearest_neighbor(&lines, 0, 1, false));
        assert!(is_mutual_nearest_neighbor(&lines, 1, 2, false));
        assert!(is_mutual_nearest_neighbor(&lines, 3, 4, false));
        // 跨行、反向或自身均非互为最近邻
        assert!(!is_mutual_nearest_neighbor(&lines, 0, 2, false));
        assert!(!is_mutual_nearest_neighbor(&lines, 1, 0, false));
        assert!(!is_mutual_nearest_neighbor(&lines, 0, 0, false));
        // 正文与旁侧边栏跨栏跳变不得判为互为最近邻
        assert!(!is_mutual_nearest_neighbor(&lines, 0, 3, false));
        assert!(!is_mutual_nearest_neighbor(&lines, 2, 3, false));
        assert!(!is_mutual_nearest_neighbor(&lines, 1, 4, false));

        // 竖排模式：右向左相邻列互为最近邻，同列上下段与隔列跳转均返回 false
        let vertical = vec![
            mk_box_line("右列上", 240.0, 20.0, 264.0, 110.0),
            mk_box_line("右列下", 240.0, 120.0, 264.0, 210.0),
            mk_box_line("中列上", 160.0, 20.0, 184.0, 110.0),
            mk_box_line("左列上", 80.0, 20.0, 104.0, 110.0),
        ];
        assert!(is_mutual_nearest_neighbor(&vertical, 0, 2, true));
        assert!(is_mutual_nearest_neighbor(&vertical, 2, 3, true));
        assert!(!is_mutual_nearest_neighbor(&vertical, 0, 3, true));
        assert!(!is_mutual_nearest_neighbor(&vertical, 0, 1, true));
    }

    #[test]
    fn log_height_ratio_is_symmetric_and_guards_non_positive() {
        assert_eq!(log_height_ratio(16.0, 16.0), 0.0);
        let up = log_height_ratio(32.0, 16.0);
        let down = log_height_ratio(16.0, 32.0);
        assert!((up - down).abs() < 1e-6);
        assert!((up - 2.0f32.ln()).abs() < 1e-6);
        assert!(up > 0.30);

        // 零值、负值与极小退化高度均安全返回 0.0
        assert_eq!(log_height_ratio(0.0, 16.0), 0.0);
        assert_eq!(log_height_ratio(16.0, 0.0), 0.0);
        assert_eq!(log_height_ratio(-8.0, 16.0), 0.0);
        assert_eq!(log_height_ratio(1e-7, 24.0), 0.0);
    }
}
