// SPDX-License-Identifier: GPL-3.0-only
//! 本地离线表格识别与多格式导出（纯 Rust，零云端依赖）：
//! 1) 可选像素边框线检测（水平/垂直投影），兼容有框线表格与无框线对齐表格；
//! 2) 行聚类（框线带优先 + Y 中心 0.55 倍中位行高容差）与列聚类（竖线带 + X 区间投影纵沟）；
//! 3) 支持导出 TSV（直接粘贴进 Excel / WPS）、RFC 4180 CSV 与 Markdown 表格。

use tiny_skia::Pixmap;

use super::columns::median_line_height;
use super::{OcrDocument, OcrLine};

/// 从像素图检测到的表格横竖框线位置（图像像素坐标）。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GridLines {
    pub h_lines: Vec<f32>,
    pub v_lines: Vec<f32>,
}

/// 识别重建后的二维表格网格。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableGrid {
    pub rows: usize,
    pub cols: usize,
    pub cells: Vec<Vec<String>>,
}

impl TableGrid {
    /// 导出制表符分隔文本（TSV），可直接粘贴进 Excel / WPS / Google Sheets。
    pub fn to_tsv(&self) -> String {
        self.cells
            .iter()
            .map(|row| {
                row.iter()
                    .map(|cell| escape_tsv_cell(cell))
                    .collect::<Vec<_>>()
                    .join("\t")
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// 导出符合 RFC 4180 规范的 CSV 文本。
    pub fn to_csv(&self) -> String {
        self.cells
            .iter()
            .map(|row| {
                row.iter()
                    .map(|cell| escape_csv_cell(cell))
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// 导出标准 GitHub 风格 Markdown 表格（首行作为表头）。
    pub fn to_markdown(&self) -> String {
        if self.rows == 0 || self.cols == 0 {
            return String::new();
        }
        let mut out = Vec::with_capacity(self.rows + 1);
        for (ri, row) in self.cells.iter().enumerate() {
            let line = format!(
                "| {} |",
                row.iter().map(|c| escape_md_cell(c)).collect::<Vec<_>>().join(" | ")
            );
            out.push(line);
            if ri == 0 {
                let sep = vec!["---"; self.cols].join(" | ");
                out.push(format!("| {sep} |"));
            }
        }
        out.join("\n")
    }
}

/// 从 `Pixmap` 灰度图检测水平与垂直表格框线。
///
/// 通过沿线平滑度与跨线对比度联合过滤文本笔画，仅保留连续长度达到阈值的直线。
pub fn detect_grid_lines(pixmap: &Pixmap) -> GridLines {
    let w = pixmap.width() as usize;
    let h = pixmap.height() as usize;
    if w < 16 || h < 16 {
        return GridLines::default();
    }

    let luma = pixmap_to_luma(pixmap);
    let min_h_run = ((w as f32) * 0.35).max(32.0) as usize;
    let min_v_run = ((h as f32) * 0.30).max(24.0) as usize;
    let min_h_total = ((w as f32) * 0.40) as usize;
    let min_v_total = ((h as f32) * 0.35) as usize;

    let mut h_candidates = Vec::new();
    for y in 1..h.saturating_sub(1) {
        let mut best_run = 0usize;
        let mut cur_run = 0usize;
        let mut gap = 0usize;
        let mut total = 0usize;
        for x in 1..w.saturating_sub(1) {
            let v = luma[y * w + x] as i16;
            let left = luma[y * w + (x - 1)] as i16;
            let smooth = (v - left).abs() <= 14;
            let contrast = cross_contrast_y(&luma, w, h, x, y, v) >= 16;
            if smooth && contrast {
                total += 1;
                cur_run += 1 + gap;
                gap = 0;
                best_run = best_run.max(cur_run);
            } else if cur_run > 0 && gap < 2 {
                gap += 1;
            } else {
                cur_run = 0;
                gap = 0;
            }
        }
        if best_run >= min_h_run || total >= min_h_total {
            h_candidates.push(y as f32);
        }
    }

    let mut v_candidates = Vec::new();
    for x in 1..w.saturating_sub(1) {
        let mut best_run = 0usize;
        let mut cur_run = 0usize;
        let mut gap = 0usize;
        let mut total = 0usize;
        for y in 1..h.saturating_sub(1) {
            let v = luma[y * w + x] as i16;
            let up = luma[(y - 1) * w + x] as i16;
            let smooth = (v - up).abs() <= 14;
            let contrast = cross_contrast_x(&luma, w, x, y, v) >= 16;
            if smooth && contrast {
                total += 1;
                cur_run += 1 + gap;
                gap = 0;
                best_run = best_run.max(cur_run);
            } else if cur_run > 0 && gap < 2 {
                gap += 1;
            } else {
                cur_run = 0;
                gap = 0;
            }
        }
        if best_run >= min_v_run || total >= min_v_total {
            v_candidates.push(x as f32);
        }
    }

    GridLines {
        h_lines: cluster_coords(&h_candidates, 4.0),
        v_lines: cluster_coords(&v_candidates, 4.0),
    }
}

/// 从 OCR 文档与可选原图像素框线提示重建二维表格；非表格内容返回 `None`。
pub fn extract_table(doc: &OcrDocument, pixmap: Option<&Pixmap>) -> Option<TableGrid> {
    let grid = pixmap.map(detect_grid_lines);
    extract_table_from_lines(&doc.lines, grid.as_ref())
}

/// 面向任意 `OcrLine` 切片的表格重建核心（供全图表格识别与文档内嵌表格复用）。
pub(crate) fn extract_table_from_lines(lines: &[OcrLine], grid: Option<&GridLines>) -> Option<TableGrid> {
    if lines.len() < 2 {
        return None;
    }

    let h_med = median_line_height(lines);
    let (mut min_x, mut min_y, mut max_x, mut max_y) =
        (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
    for l in lines {
        min_x = min_x.min(l.bbox[0]);
        min_y = min_y.min(l.bbox[1]);
        max_x = max_x.max(l.bbox[2]);
        max_y = max_y.max(l.bbox[3]);
    }

    // 过滤仅落入当前文本区域附近的框线
    let local_h: Vec<f32> = grid
        .map(|g| {
            g.h_lines
                .iter()
                .copied()
                .filter(|&y| y >= min_y - h_med * 2.0 && y <= max_y + h_med * 2.0)
                .collect()
        })
        .unwrap_or_default();
    let local_v: Vec<f32> = grid
        .map(|g| {
            g.v_lines
                .iter()
                .copied()
                .filter(|&x| x >= min_x - h_med * 2.0 && x <= max_x + h_med * 2.0)
                .collect()
        })
        .unwrap_or_default();

    // 1) 行聚类
    let row_groups = cluster_rows(lines, &local_h, h_med);
    if row_groups.len() < 2 {
        return None;
    }

    // 2) 列边界发现（竖线优先，缺失或不足时回退 X 区间投影纵沟）
    let (col_bounds, col_count) = discover_columns(lines, &row_groups, &local_v, h_med)?;
    if col_count < 2 {
        return None;
    }

    // 3) 单元格映射与文本合并
    let mut cells = vec![vec![String::new(); col_count]; row_groups.len()];
    let mut multi_cell_rows = 0usize;
    let mut non_empty_cells = 0usize;

    for (ri, r_indices) in row_groups.iter().enumerate() {
        let mut buckets: Vec<Vec<usize>> = vec![Vec::new(); col_count];
        for &li in r_indices {
            let cx = (lines[li].bbox[0] + lines[li].bbox[2]) * 0.5;
            let ci = col_bounds.partition_point(|&bx| bx <= cx).min(col_count - 1);
            buckets[ci].push(li);
        }

        let mut row_non_empty = 0usize;
        for (ci, mut items) in buckets.into_iter().enumerate() {
            if items.is_empty() {
                continue;
            }
            row_non_empty += 1;
            non_empty_cells += 1;
            items.sort_by(|&a, &b| {
                let ya = (lines[a].bbox[1] + lines[a].bbox[3]) * 0.5;
                let yb = (lines[b].bbox[1] + lines[b].bbox[3]) * 0.5;
                if (ya - yb).abs() <= h_med * 0.55 {
                    lines[a].bbox[0].total_cmp(&lines[b].bbox[0])
                } else {
                    ya.total_cmp(&yb)
                }
            });
            let mut text = String::new();
            for &li in &items {
                let piece = lines[li].text.trim();
                if piece.is_empty() {
                    continue;
                }
                if !text.is_empty() && needs_join_space(&text, piece) {
                    text.push(' ');
                }
                text.push_str(piece);
            }
            cells[ri][ci] = text;
        }
        if row_non_empty >= 2 {
            multi_cell_rows += 1;
        }
    }

    // 裁剪首尾完全空白的列
    let (cells, cols) = trim_empty_edge_cols(cells);
    if cols < 2 {
        return None;
    }
    let rows = cells.len();
    let has_bordered_grid = local_h.len() >= 2 && local_v.len() >= 2;
    if multi_cell_rows < 2 && !(has_bordered_grid && non_empty_cells >= 2) {
        return None;
    }

    Some(TableGrid { rows, cols, cells })
}

/// 将行按水平框线带与 Y 中心容差聚合成有序行列表。
fn cluster_rows(lines: &[OcrLine], h_lines: &[f32], h_med: f32) -> Vec<Vec<usize>> {
    let mut idxs: Vec<usize> = (0..lines.len()).collect();
    idxs.sort_by(|&a, &b| {
        let ya = (lines[a].bbox[1] + lines[a].bbox[3]) * 0.5;
        let yb = (lines[b].bbox[1] + lines[b].bbox[3]) * 0.5;
        ya.total_cmp(&yb)
            .then_with(|| lines[a].bbox[0].total_cmp(&lines[b].bbox[0]))
    });

    if h_lines.len() >= 2 {
        let mut bands: Vec<Vec<usize>> = vec![Vec::new(); h_lines.len() + 1];
        for &li in &idxs {
            let cy = (lines[li].bbox[1] + lines[li].bbox[3]) * 0.5;
            let bi = h_lines.partition_point(|&hy| hy <= cy);
            bands[bi].push(li);
        }
        let populated: Vec<Vec<usize>> = bands.into_iter().filter(|b| !b.is_empty()).collect();
        let sparse_rules = h_lines.len() <= 3;
        if populated.len() >= 2 {
            let mut rows = Vec::new();
            for band in populated {
                // 若某一框线带纵向跨度过大（例如仅检测到表头/底边分隔线的三线表），
                // 或稀疏横线表（<= 3 条横线）中单带内存在 >=2 个多列独立水平行，带内继续按 Y 中心细分行；
                // 完整带边框网格表严格尊重横线边界，避免把多行折行单元格拆成两条记录。
                let by0 = band.iter().map(|&i| lines[i].bbox[1]).fold(f32::INFINITY, f32::min);
                let by1 = band.iter().map(|&i| lines[i].bbox[3]).fold(f32::NEG_INFINITY, f32::max);
                if sparse_rules && (by1 - by0) > h_med * 3.2 {
                    rows.extend(cluster_rows_by_y(lines, &band, h_med));
                } else if sparse_rules && (by1 - by0) > h_med * 1.6 && band.len() >= 4 {
                    let sub = cluster_rows_by_y(lines, &band, h_med);
                    let multi_col_subs = sub.iter().filter(|r| r.len() >= 2).count();
                    if multi_col_subs >= 2 {
                        rows.extend(sub);
                    } else {
                        rows.push(band);
                    }
                } else {
                    rows.push(band);
                }
            }
            return rows;
        }
    }

    cluster_rows_by_y(lines, &idxs, h_med)
}

fn cluster_rows_by_y(lines: &[OcrLine], sorted_idxs: &[usize], h_med: f32) -> Vec<Vec<usize>> {
    let tol = (h_med * 0.55).max(4.0);
    let mut rows: Vec<(f32, f32, f32, Vec<usize>)> = Vec::new();
    for &li in sorted_idxs {
        let [_, y0, _, y1] = lines[li].bbox;
        let cy = (y0 + y1) * 0.5;
        let mut placed = false;
        for row in &mut rows {
            let row_cy = row.0;
            let ov = (row.2.min(y1) - row.1.max(y0)).max(0.0);
            let min_h = (row.2 - row.1).min(y1 - y0).max(1.0);
            if (cy - row_cy).abs() <= tol || ov / min_h >= 0.45 {
                let n = row.3.len() as f32;
                row.0 = (row.0 * n + cy) / (n + 1.0);
                row.1 = row.1.min(y0);
                row.2 = row.2.max(y1);
                row.3.push(li);
                placed = true;
                break;
            }
        }
        if !placed {
            rows.push((cy, y0, y1, vec![li]));
        }
    }
    rows.sort_by(|a, b| a.0.total_cmp(&b.0));
    rows.into_iter()
        .map(|(_, _, _, mut r)| {
            r.sort_by(|&a, &b| lines[a].bbox[0].total_cmp(&lines[b].bbox[0]));
            r
        })
        .collect()
}

/// 发现列分隔坐标 `col_bounds`（长度为 `col_count - 1`）与列数 `col_count`。
fn discover_columns(
    lines: &[OcrLine],
    row_groups: &[Vec<usize>],
    v_lines: &[f32],
    h_med: f32,
) -> Option<(Vec<f32>, usize)> {
    // 1) 若存在足够垂直框线且有效切分出 >= 2 列，优先采用框线边界
    if !v_lines.is_empty() {
        let mut populated = vec![false; v_lines.len() + 1];
        for l in lines {
            let cx = (l.bbox[0] + l.bbox[2]) * 0.5;
            let bi = v_lines.partition_point(|&vx| vx <= cx);
            populated[bi] = true;
        }
        if let (Some(first), Some(last)) = (populated.iter().position(|&p| p), populated.iter().rposition(|&p| p))
            && last > first
        {
            let inner_bounds: Vec<f32> = v_lines[first..last].to_vec();
            let cols = inner_bounds.len() + 1;
            // 验证各行内同竖线带是否存在多段大间距分离内容（防止仅检测到外框）
            let mut split_inside = 0usize;
            for r in row_groups {
                let mut counts = vec![0usize; cols];
                for &li in r {
                    let cx = (lines[li].bbox[0] + lines[li].bbox[2]) * 0.5;
                    let ci = inner_bounds.partition_point(|&vx| vx <= cx).min(cols - 1);
                    counts[ci] += 1;
                }
                if counts.iter().any(|&c| c >= 2) {
                    split_inside += 1;
                }
            }
            if split_inside * 2 < row_groups.len() {
                return Some((inner_bounds, cols));
            }
        }
    }

    // 2) 严格 X 区间投影：合并所有元素的水平区间，间隙中点即列边界
    let mut intervals: Vec<(f32, f32)> = lines
        .iter()
        .map(|l| {
            let w = (l.bbox[2] - l.bbox[0]).max(1.0);
            let shrink = (w * 0.04).min(2.0);
            (l.bbox[0] + shrink, l.bbox[2] - shrink)
        })
        .collect();
    intervals.sort_by(|a, b| a.0.total_cmp(&b.0));

    let mut merged: Vec<(f32, f32)> = Vec::new();
    for (x0, x1) in intervals {
        if let Some(last) = merged.last_mut()
            && x0 <= last.1 + 1.0
        {
            last.1 = last.1.max(x1);
        } else {
            merged.push((x0, x1));
        }
    }

    if merged.len() >= 2 {
        let bounds: Vec<f32> = merged.windows(2).map(|w| (w[0].1 + w[1].0) * 0.5).collect();
        return Some((bounds, merged.len()));
    }

    // 3) 容错谷值投影：当个别跨列长文本桥接两列时，利用行内间隙直方图寻找低占用纵沟
    discover_columns_by_gap_histogram(lines, row_groups, h_med)
}

fn discover_columns_by_gap_histogram(
    lines: &[OcrLine],
    row_groups: &[Vec<usize>],
    h_med: f32,
) -> Option<(Vec<f32>, usize)> {
    let min_x = lines.iter().map(|l| l.bbox[0]).fold(f32::INFINITY, f32::min);
    let max_x = lines.iter().map(|l| l.bbox[2]).fold(f32::NEG_INFINITY, f32::max);
    let span = max_x - min_x;
    if span <= h_med * 2.0 {
        return None;
    }

    let step = 2.0f32;
    let bins = ((span / step).ceil() as usize).clamp(4, 2048);
    let mut occ = vec![0usize; bins];
    let mut gap_votes = vec![0usize; bins];

    for r in row_groups {
        let mut row_seen = vec![false; bins];
        for &li in r {
            let b0 = (((lines[li].bbox[0] - min_x) / step).floor() as usize).min(bins - 1);
            let b1 = (((lines[li].bbox[2] - min_x) / step).ceil() as usize).min(bins);
            for slot in &mut row_seen[b0..b1] {
                *slot = true;
            }
        }
        for (i, &s) in row_seen.iter().enumerate() {
            if s {
                occ[i] += 1;
            }
        }
        for pair in r.windows(2) {
            let g0 = lines[pair[0]].bbox[2];
            let g1 = lines[pair[1]].bbox[0];
            if g1 - g0 >= (h_med * 0.35).max(3.0) {
                let b0 = (((g0 - min_x) / step).ceil() as usize).min(bins - 1);
                let b1 = (((g1 - min_x) / step).floor() as usize).min(bins);
                for slot in &mut gap_votes[b0..b1.max(b0)] {
                    *slot += 1;
                }
            }
        }
    }

    let max_cross = (row_groups.len() / 4).max(1);
    let mut valley_xs = Vec::new();
    let mut i = 0usize;
    while i < bins {
        if gap_votes[i] >= 2 && occ[i] <= max_cross {
            let start = i;
            let mut best_i = i;
            while i < bins && gap_votes[i] >= 2 && occ[i] <= max_cross {
                if occ[i] < occ[best_i] || (occ[i] == occ[best_i] && gap_votes[i] > gap_votes[best_i]) {
                    best_i = i;
                }
                i += 1;
            }
            if start > 0 && i < bins {
                valley_xs.push(min_x + (best_i as f32 + 0.5) * step);
            }
        } else {
            i += 1;
        }
    }

    if valley_xs.is_empty() {
        return None;
    }
    let cols = valley_xs.len() + 1;
    Some((valley_xs, cols))
}

fn trim_empty_edge_cols(mut cells: Vec<Vec<String>>) -> (Vec<Vec<String>>, usize) {
    let Some(orig_cols) = cells.first().map(Vec::len) else {
        return (cells, 0);
    };
    let mut first = 0usize;
    while first < orig_cols && cells.iter().all(|r| r[first].is_empty()) {
        first += 1;
    }
    let mut last = orig_cols;
    while last > first && cells.iter().all(|r| r[last - 1].is_empty()) {
        last -= 1;
    }
    let cols = last.saturating_sub(first);
    if first > 0 || last < orig_cols {
        for r in &mut cells {
            *r = r[first..last].to_vec();
        }
    }
    (cells, cols)
}

fn pixmap_to_luma(pixmap: &Pixmap) -> Vec<u8> {
    let data = pixmap.data();
    let mut out = Vec::with_capacity((pixmap.width() as usize) * (pixmap.height() as usize));
    for px in data.as_chunks::<4>().0 {
        let a = px[3] as u32;
        if a == 0 {
            out.push(255);
            continue;
        }
        // Pixmap 为 straight RGBA：透明像素按白底合成后取标准亮度
        let inv = 255 - a;
        let r = (px[0] as u32 * a + 255 * inv) / 255;
        let g = (px[1] as u32 * a + 255 * inv) / 255;
        let b = (px[2] as u32 * a + 255 * inv) / 255;
        out.push(((r * 77 + g * 150 + b * 29) >> 8) as u8);
    }
    out
}

fn cross_contrast_y(luma: &[u8], w: usize, h: usize, x: usize, y: usize, v: i16) -> i16 {
    let mut best = 0i16;
    for d in [1usize, 2, 3] {
        if y >= d {
            best = best.max((v - luma[(y - d) * w + x] as i16).abs());
        }
        if y + d < h {
            best = best.max((v - luma[(y + d) * w + x] as i16).abs());
        }
    }
    best
}

fn cross_contrast_x(luma: &[u8], w: usize, x: usize, y: usize, v: i16) -> i16 {
    let mut best = 0i16;
    for d in [1usize, 2, 3] {
        if x >= d {
            best = best.max((v - luma[y * w + (x - d)] as i16).abs());
        }
        if x + d < w {
            best = best.max((v - luma[y * w + (x + d)] as i16).abs());
        }
    }
    best
}

fn cluster_coords(sorted: &[f32], max_gap: f32) -> Vec<f32> {
    if sorted.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut sum = sorted[0];
    let mut cnt = 1.0f32;
    let mut prev = sorted[0];
    for &c in &sorted[1..] {
        if c - prev <= max_gap {
            sum += c;
            cnt += 1.0;
        } else {
            out.push(sum / cnt);
            sum = c;
            cnt = 1.0;
        }
        prev = c;
    }
    out.push(sum / cnt);
    out
}

fn needs_join_space(left: &str, right: &str) -> bool {
    let (Some(a), Some(b)) = (left.chars().last(), right.chars().next()) else {
        return false;
    };
    if a.is_whitespace() || b.is_whitespace() {
        return false;
    }
    !(is_cjk(a) || is_cjk(b))
}

fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x3000..=0x303F
            | 0x3040..=0x30FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0xFF00..=0xFFEF
    )
}

fn escape_tsv_cell(cell: &str) -> String {
    if cell.contains(['\t', '\n', '\r', '"']) {
        format!("\"{}\"", cell.replace('"', "\"\""))
    } else {
        cell.to_string()
    }
}

fn escape_csv_cell(cell: &str) -> String {
    if cell.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", cell.replace('"', "\"\""))
    } else {
        cell.to_string()
    }
}

fn escape_md_cell(cell: &str) -> String {
    cell.replace('|', "\\|")
        .replace("\r\n", "<br>")
        .replace(['\n', '\r'], "<br>")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ocr::layout::reconstruct;
    use crate::ocr::rapid::build_char_boxes_weighted;
    use tiny_skia::{Color, Paint, Rect, Transform};

    fn mk_line(text: &str, x0: f32, y0: f32, x1: f32, y1: f32) -> OcrLine {
        let bbox = [x0, y0, x1, y1];
        OcrLine {
            text: text.to_string(),
            quad: [[x0, y0], [x1, y0], [x1, y1], [x0, y1]],
            bbox,
            chars: build_char_boxes_weighted(text, bbox),
            score: 0.99,
            same_row_as_prev: false,
            row_gap_px: 0.0,
            paragraph: 0,
        }
    }

    #[test]
    fn extracts_3x4_borderless_cjk_numeric_table() {
        let lines = vec![
            mk_line("项目", 20.0, 20.0, 80.0, 38.0),
            mk_line("一季度", 130.0, 20.0, 190.0, 38.0),
            mk_line("二季度", 240.0, 20.0, 300.0, 38.0),
            mk_line("合计", 350.0, 20.0, 400.0, 38.0),
            mk_line("收入", 20.0, 56.0, 70.0, 74.0),
            mk_line("120.5", 130.0, 56.0, 185.0, 74.0),
            mk_line("145.0", 240.0, 56.0, 295.0, 74.0),
            mk_line("265.5", 350.0, 56.0, 405.0, 74.0),
            mk_line("利润", 20.0, 92.0, 70.0, 110.0),
            mk_line("32.1", 130.0, 92.0, 175.0, 110.0),
            mk_line("41.9", 240.0, 92.0, 285.0, 110.0),
            mk_line("74.0", 350.0, 92.0, 395.0, 110.0),
        ];
        let doc = reconstruct(lines, vec![], "test".into(), 5, 460, 140);
        let grid = extract_table(&doc, None).expect("应识别出 3x4 表格");
        assert_eq!(grid.rows, 3);
        assert_eq!(grid.cols, 4);
        assert_eq!(grid.cells[0], vec!["项目", "一季度", "二季度", "合计"]);
        assert_eq!(grid.cells[1], vec!["收入", "120.5", "145.0", "265.5"]);
        assert_eq!(grid.cells[2], vec!["利润", "32.1", "41.9", "74.0"]);
        assert!(grid.to_tsv().starts_with("项目\t一季度\t二季度\t合计\n"));
        assert!(grid.to_markdown().contains("| --- | --- | --- | --- |"));
    }

    #[test]
    fn handles_sparse_empty_cells_cleanly() {
        let lines = vec![
            mk_line("姓名", 20.0, 20.0, 70.0, 36.0),
            mk_line("部门", 140.0, 20.0, 190.0, 36.0),
            mk_line("备注", 260.0, 20.0, 310.0, 36.0),
            // 第二行中间列为空
            mk_line("张三", 20.0, 54.0, 70.0, 70.0),
            mk_line("已确认", 260.0, 54.0, 320.0, 70.0),
            // 第三行末列为空
            mk_line("李四", 20.0, 88.0, 70.0, 104.0),
            mk_line("研发部", 140.0, 88.0, 200.0, 104.0),
        ];
        let doc = reconstruct(lines, vec![], "test".into(), 5, 360, 130);
        let grid = extract_table(&doc, None).expect("稀疏表格应正确对齐空列");
        assert_eq!(grid.rows, 3);
        assert_eq!(grid.cols, 3);
        assert_eq!(grid.cells[1], vec!["张三", "", "已确认"]);
        assert_eq!(grid.cells[2], vec!["李四", "研发部", ""]);
    }

    #[test]
    fn detects_bordered_grid_lines_and_multiline_cell() {
        let mut pm = Pixmap::new(360, 180).unwrap();
        pm.fill(Color::WHITE);
        let mut paint = Paint::default();
        paint.set_color_rgba8(60, 60, 60, 255);

        // 绘 3 行 2 列完整框线
        for &y in &[20.0f32, 60.0, 120.0, 160.0] {
            pm.fill_rect(
                Rect::from_xywh(20.0, y, 320.0, 2.0).unwrap(),
                &paint,
                Transform::identity(),
                None,
            );
        }
        for &x in &[20.0f32, 160.0, 340.0] {
            pm.fill_rect(
                Rect::from_xywh(x, 20.0, 2.0, 142.0).unwrap(),
                &paint,
                Transform::identity(),
                None,
            );
        }

        let gl = detect_grid_lines(&pm);
        assert_eq!(gl.h_lines.len(), 4, "应检出 4 条水平框线：{:?}", gl.h_lines);
        assert_eq!(gl.v_lines.len(), 3, "应检出 3 条垂直框线：{:?}", gl.v_lines);

        // 第二行右侧单元格内包含两行折行文本
        let lines = vec![
            mk_line("字段", 30.0, 30.0, 80.0, 48.0),
            mk_line("说明", 170.0, 30.0, 220.0, 48.0),
            mk_line("编码", 30.0, 72.0, 80.0, 90.0),
            mk_line("第一行说明", 170.0, 68.0, 270.0, 86.0),
            mk_line("第二行续写", 170.0, 92.0, 270.0, 110.0),
            mk_line("状态", 30.0, 130.0, 80.0, 148.0),
            mk_line("正常", 170.0, 130.0, 220.0, 148.0),
        ];
        let doc = reconstruct(lines, vec![], "test".into(), 5, 360, 180);
        let grid = extract_table(&doc, Some(&pm)).expect("带框线表格应识别成功");
        assert_eq!(grid.rows, 3);
        assert_eq!(grid.cols, 2);
        assert_eq!(grid.cells[1][0], "编码");
        assert_eq!(grid.cells[1][1], "第一行说明第二行续写");
    }

    #[test]
    fn escapes_csv_quotes_and_markdown_pipes() {
        let grid = TableGrid {
            rows: 2,
            cols: 2,
            cells: vec![
                vec!["Key".into(), "Value".into()],
                vec!["a, \"b\"".into(), "left | right\nnext".into()],
            ],
        };
        assert_eq!(grid.to_csv(), "Key,Value\n\"a, \"\"b\"\"\",\"left | right\nnext\"");
        assert_eq!(
            grid.to_markdown(),
            "| Key | Value |\n| --- | --- |\n| a, \"b\" | left \\| right<br>next |"
        );
    }
}
