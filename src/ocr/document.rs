// SPDX-License-Identifier: GPL-3.0-only
//! 本地离线文档结构识别与 Markdown / RTF 导出（纯 Rust，零外部依赖）：
//! 1) 基于中位行高识别一级/二级标题；
//! 2) 识别无序列表与中英文有序列表；
//! 3) 识别文档中连续多列对齐区域并转为内嵌 `TableGrid`；
//! 4) 智能合并正文折行（中文无多余空格、英文自动补空格与断词连字符还原）；
//! 5) 支持导出标准 Markdown 与 Word / WPS 原生可打开的 RTF 1.0 文档（含中文 `\uN?` 转义与原生表格）。

use tiny_skia::Pixmap;

use super::columns::{
    angle_diff_deg, is_vertical_cjk_block, median_line_height, normal_overlap_ratio, project_line_normal,
    project_line_tangent, quad_baseline_angle,
};
use super::table::{GridLines, TableGrid, detect_grid_lines, extract_table_from_lines};
use super::{OcrDocument, OcrLine};

/// 重建后的逻辑文档块。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocBlock {
    Heading { level: u8, text: String },
    Paragraph(String),
    ListItem { marker: String, text: String },
    Table(TableGrid),
}

/// 结构化文档对象。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StructuredDoc {
    pub blocks: Vec<DocBlock>,
}

/// 从 `OcrDocument`（与可选原图像素框线提示）重建结构化文档。
pub fn extract_document(doc: &OcrDocument, pixmap: Option<&Pixmap>) -> StructuredDoc {
    StructuredDoc::from_ocr(doc, pixmap)
}

impl StructuredDoc {
    /// 从 `OcrDocument` 与可选 `Pixmap` 框线提示提取结构化文档。
    pub fn from_ocr(doc: &OcrDocument, pixmap: Option<&Pixmap>) -> Self {
        if doc.lines.is_empty() {
            return Self { blocks: Vec::new() };
        }
        let grid = pixmap.map(detect_grid_lines);
        let h_med = median_line_height(&doc.lines);
        let rows = group_visual_rows(&doc.lines, h_med);
        let mut blocks: Vec<DocBlock> = Vec::new();

        let mut ri = 0usize;
        while ri < rows.len() {
            // 1) 优先探测连续多列对齐行，尝试聚合为表格块
            if is_multi_col_row(&doc.lines, &rows[ri], grid.as_ref(), h_med) {
                let start = ri;
                let mut end = ri + 1;
                while end < rows.len() {
                    let vgap = rows[end].y0 - rows[end - 1].y1;
                    if vgap > h_med * 3.0 {
                        break;
                    }
                    if is_multi_col_row(&doc.lines, &rows[end], grid.as_ref(), h_med) {
                        end += 1;
                    } else if end + 1 < rows.len()
                        && (rows[end + 1].y0 - rows[end].y1) <= h_med * 2.5
                        && is_multi_col_row(&doc.lines, &rows[end + 1], grid.as_ref(), h_med)
                    {
                        // 允许表格内部存在单单元格稀疏行
                        end += 1;
                    } else {
                        break;
                    }
                }
                if end - start >= 2 {
                    let sub_lines: Vec<OcrLine> = rows[start..end]
                        .iter()
                        .flat_map(|r| r.indices.iter().map(|&idx| doc.lines[idx].clone()))
                        .collect();
                    if let Some(table) = extract_table_from_lines(&sub_lines, grid.as_ref()) {
                        blocks.push(DocBlock::Table(table));
                        ri = end;
                        continue;
                    }
                }
            }

            let row = &rows[ri];
            let text = join_row_segments(&doc.lines, &row.indices, h_med);
            if text.trim().is_empty() {
                ri += 1;
                continue;
            }

            // 2) 标题识别（字号显著高于正文且简短非陈述长句）
            if let Some(level) = detect_heading_level(row.height, h_med, &text) {
                blocks.push(DocBlock::Heading {
                    level,
                    text: text.trim().to_string(),
                });
                ri += 1;
                continue;
            }

            // 3) 列表项识别（支持折行续接）
            if let Some((marker, mut item_text)) = parse_list_prefix(&text) {
                let mut prev_y1 = row.y1;
                let base_x0 = row.x0;
                ri += 1;
                while ri < rows.len() {
                    if is_multi_col_row(&doc.lines, &rows[ri], grid.as_ref(), h_med) {
                        break;
                    }
                    let next = &rows[ri];
                    let vgap = next.y0 - prev_y1;
                    let next_text = join_row_segments(&doc.lines, &next.indices, h_med);
                    if vgap > h_med * 0.90
                        || detect_heading_level(next.height, h_med, &next_text).is_some()
                        || parse_list_prefix(&next_text).is_some()
                        || next.x0 < base_x0 - h_med * 0.6
                    {
                        break;
                    }
                    append_wrapped(&mut item_text, next_text.trim());
                    prev_y1 = next.y1;
                    ri += 1;
                }
                blocks.push(DocBlock::ListItem {
                    marker,
                    text: item_text,
                });
                continue;
            }

            // 4) 普通正文段落（按行距、字高、左缘与句末短行合并折行）
            let mut para = text.trim().to_string();
            let mut prev_y1 = row.y1;
            let mut prev_h = row.height;
            let mut para_left = row.x0;
            let mut para_max_w = row.x1 - row.x0;
            let mut prev_w = para_max_w;
            let mut para_rows = 1usize;
            ri += 1;

            while ri < rows.len() {
                if is_multi_col_row(&doc.lines, &rows[ri], grid.as_ref(), h_med) {
                    break;
                }
                let next = &rows[ri];
                let next_text = join_row_segments(&doc.lines, &next.indices, h_med);
                let trimmed = next_text.trim();
                if trimmed.is_empty()
                    || detect_heading_level(next.height, h_med, trimmed).is_some()
                    || parse_list_prefix(trimmed).is_some()
                {
                    break;
                }
                let vgap = next.y0 - prev_y1;
                let h_ratio = next.height / prev_h.max(1.0);
                let close_y = vgap >= -prev_h * 0.4 && vgap <= prev_h.max(next.height) * 0.90;
                let similar_font = (0.72..=1.38).contains(&h_ratio);
                let aligned_left = (next.x0 - para_left).abs() <= h_med * 1.4
                    || (para_rows == 1 && (para_left - next.x0) > h_med * 0.6 && (para_left - next.x0) <= h_med * 3.2);
                let prev_short_stop =
                    ends_hard_sentence(&para) && para_max_w > h_med * 6.0 && prev_w < para_max_w * 0.78;
                if !(close_y && similar_font && aligned_left && !prev_short_stop) {
                    break;
                }
                append_wrapped(&mut para, trimmed);
                if para_rows == 1 && next.x0 < para_left {
                    para_left = next.x0;
                }
                prev_y1 = next.y1;
                prev_h = next.height;
                prev_w = next.x1 - next.x0;
                para_max_w = para_max_w.max(prev_w);
                para_rows += 1;
                ri += 1;
            }
            blocks.push(DocBlock::Paragraph(para));
        }

        Self { blocks }
    }

    /// 导出结构化 Markdown 文本。
    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        for (i, block) in self.blocks.iter().enumerate() {
            if i > 0 {
                let consecutive_list = matches!(self.blocks[i - 1], DocBlock::ListItem { .. })
                    && matches!(block, DocBlock::ListItem { .. });
                out.push_str(if consecutive_list { "\n" } else { "\n\n" });
            }
            match block {
                DocBlock::Heading { level, text } => {
                    let hashes = "#".repeat((*level).clamp(1, 6) as usize);
                    out.push_str(&format!("{hashes} {text}"));
                }
                DocBlock::Paragraph(text) => out.push_str(text),
                DocBlock::ListItem { marker, text } => {
                    out.push_str(&format_md_list_item(marker, text));
                }
                DocBlock::Table(grid) => out.push_str(&grid.to_markdown()),
            }
        }
        out
    }

    /// 导出 Word / WPS 原生可打开的 RTF 1.0 文档（零外部依赖，全 Unicode `\uN?` 转义 + 原生表格）。
    pub fn to_rtf(&self) -> String {
        let mut out = String::from(
            "{\\rtf1\\ansi\\ansicpg936\\deff0{\\fonttbl{\\f0\\fnil\\fcharset134 Microsoft YaHei;}{\\f1\\fswiss\\fcharset0 Segoe UI;}}\\viewkind4\\uc1\n",
        );

        for block in &self.blocks {
            match block {
                DocBlock::Heading { level, text } => {
                    let (fs, sa) = match level {
                        1 => (36, 160),
                        2 => (28, 120),
                        _ => (24, 100),
                    };
                    out.push_str(&format!(
                        "\\pard\\sa{sa}\\f0\\b\\fs{fs} {}\\b0\\fs22\\par\n",
                        rtf_escape(text)
                    ));
                }
                DocBlock::Paragraph(text) => {
                    out.push_str(&format!("\\pard\\sa120\\f0\\fs22 {}\\par\n", rtf_escape(text)));
                }
                DocBlock::ListItem { marker, text } => {
                    out.push_str(&format!(
                        "\\pard\\li360\\sa80\\f0\\fs22 {} {}\\par\n",
                        rtf_escape(marker),
                        rtf_escape(text)
                    ));
                }
                DocBlock::Table(grid) => {
                    write_rtf_table(&mut out, grid);
                }
            }
        }
        out.push('}');
        out
    }
}

struct VisualRow {
    indices: Vec<usize>,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    cy: f32,
    height: f32,
    sum_cos: f32,
    sum_sin: f32,
}

fn group_visual_rows(lines: &[OcrLine], h_med: f32) -> Vec<VisualRow> {
    let all: Vec<usize> = (0..lines.len()).collect();
    if is_vertical_cjk_block(lines, &all) {
        // 竖排 CJK 已经由 `reconstruct` 排好右到左、上到下顺序，每行独立作为一视觉单元保持阅读序
        return lines
            .iter()
            .enumerate()
            .map(|(li, l)| {
                let [x0, y0, x1, y1] = l.bbox;
                VisualRow {
                    indices: vec![li],
                    x0,
                    y0,
                    x1,
                    y1,
                    cy: (y0 + y1) * 0.5,
                    height: (y1 - y0).max(4.0),
                    sum_cos: 1.0,
                    sum_sin: 0.0,
                }
            })
            .collect();
    }

    let mut angles: Vec<f32> = lines.iter().map(quad_baseline_angle).collect();
    let mut sorted_angles = angles.clone();
    sorted_angles.sort_by(|a, b| a.total_cmp(b));
    let block_theta = sorted_angles.get(sorted_angles.len() / 2).copied().unwrap_or(0.0);

    let mut idxs: Vec<usize> = (0..lines.len()).collect();
    idxs.sort_by(|&a, &b| {
        let na = project_line_normal(&lines[a], block_theta);
        let nb = project_line_normal(&lines[b], block_theta);
        ((na.0 + na.1) * 0.5).total_cmp(&((nb.0 + nb.1) * 0.5)).then_with(|| {
            project_line_tangent(&lines[a], block_theta)
                .0
                .total_cmp(&project_line_tangent(&lines[b], block_theta).0)
        })
    });

    let tol = (h_med * 0.55).max(4.0);
    let mut rows: Vec<VisualRow> = Vec::new();
    for li in idxs {
        let [x0, y0, x1, y1] = lines[li].bbox;
        let ang = angles[li];
        let (ln0, ln1) = project_line_normal(&lines[li], block_theta);
        let cy = (ln0 + ln1) * 0.5;
        let mut placed = false;
        for row in &mut rows {
            let row_ang = row.sum_sin.atan2(row.sum_cos);
            if angle_diff_deg(ang, row_ang) > 20.0 {
                continue;
            }
            let sc = row.sum_cos + ang.cos();
            let ss = row.sum_sin + ang.sin();
            let shared_theta = if sc.hypot(ss) > 1e-4 { ss.atan2(sc) } else { row_ang };
            let mut rn0 = f32::INFINITY;
            let mut rn1 = f32::NEG_INFINITY;
            for &ri in &row.indices {
                let (a, b) = project_line_normal(&lines[ri], shared_theta);
                rn0 = rn0.min(a);
                rn1 = rn1.max(b);
            }
            let line_n = project_line_normal(&lines[li], shared_theta);
            let ratio = normal_overlap_ratio((rn0, rn1), line_n);
            let axis_aligned_close = block_theta.abs().to_degrees() <= 2.0 && (cy - row.cy).abs() <= tol;
            if ratio >= 0.50 || axis_aligned_close {
                let n = row.indices.len() as f32;
                row.cy = (row.cy * n + cy) / (n + 1.0);
                row.x0 = row.x0.min(x0);
                row.y0 = row.y0.min(y0);
                row.x1 = row.x1.max(x1);
                row.y1 = row.y1.max(y1);
                row.height = (rn1.max(line_n.1) - rn0.min(line_n.0)).max(4.0);
                row.sum_cos += ang.cos();
                row.sum_sin += ang.sin();
                row.indices.push(li);
                placed = true;
                break;
            }
        }
        if !placed {
            rows.push(VisualRow {
                indices: vec![li],
                x0,
                y0,
                x1,
                y1,
                cy,
                height: (ln1 - ln0).max(4.0),
                sum_cos: ang.cos(),
                sum_sin: ang.sin(),
            });
        }
    }
    rows.sort_by(|a, b| a.cy.total_cmp(&b.cy));
    for r in &mut rows {
        let theta = r.sum_sin.atan2(r.sum_cos);
        r.indices.sort_by(|&a, &b| {
            project_line_tangent(&lines[a], theta)
                .0
                .total_cmp(&project_line_tangent(&lines[b], theta).0)
        });
    }
    angles.clear();
    rows
}

fn is_multi_col_row(lines: &[OcrLine], row: &VisualRow, grid: Option<&GridLines>, h_med: f32) -> bool {
    if row.indices.len() < 2 {
        return false;
    }
    for pair in row.indices.windows(2) {
        let a = &lines[pair[0]].bbox;
        let b = &lines[pair[1]].bbox;
        let gap = b[0] - a[2];
        if gap >= h_med * 0.8 {
            return true;
        }
        if let Some(g) = grid
            && g.v_lines.iter().any(|&vx| vx > a[2] - 2.0 && vx < b[0] + 2.0)
        {
            return true;
        }
    }
    false
}

fn join_row_segments(lines: &[OcrLine], indices: &[usize], h_med: f32) -> String {
    let mut out = String::new();
    for (k, &li) in indices.iter().enumerate() {
        let piece = lines[li].text.trim();
        if piece.is_empty() {
            continue;
        }
        if k > 0 && !out.is_empty() {
            let prev = lines[indices[k - 1]].bbox;
            let cur = lines[li].bbox;
            let gap = (cur[0] - prev[2]).max(0.0);
            if gap > h_med * 0.45 || needs_space(&out, piece) {
                out.push(' ');
            }
        }
        out.push_str(piece);
    }
    out
}

fn detect_heading_level(line_h: f32, h_med: f32, text: &str) -> Option<u8> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let chars = trimmed.chars().count();
    let ends_body_punct = trimmed
        .chars()
        .last()
        .is_some_and(|c| matches!(c, '。' | '.' | '；' | ';' | ',' | '，'));
    if ends_body_punct {
        return None;
    }
    if line_h >= h_med * 1.45 && chars <= 80 {
        Some(1)
    } else if line_h >= h_med * 1.20 && chars <= 50 {
        Some(2)
    } else {
        None
    }
}

/// 识别无序/有序列表前缀，返回 `(marker, 正文)`。
pub(crate) fn parse_list_prefix(s: &str) -> Option<(String, String)> {
    let t = s.trim_start();
    // 1) 项目符号前缀
    for sym in ["• ", "· ", "- ", "* ", "▪ ", "◦ "] {
        if let Some(rest) = t.strip_prefix(sym) {
            let body = rest.trim_start();
            if !body.is_empty() {
                return Some((sym.trim().to_string(), body.to_string()));
            }
        }
    }
    for sym in ['•', '·', '▪', '◦'] {
        if let Some(rest) = t.strip_prefix(sym) {
            let body = rest.trim_start();
            if !body.is_empty() {
                return Some((sym.to_string(), body.to_string()));
            }
        }
    }

    // 2) 括号序号：`（1）` / `(1)`
    for (open, close) in [('（', '）'), ('(', ')')] {
        if let Some(after_open) = t.strip_prefix(open) {
            let digits_len = after_open.chars().take_while(|c| c.is_ascii_digit()).count();
            if (1..=3).contains(&digits_len)
                && let Some(rest) = after_open[digits_len..].strip_prefix(close)
            {
                let body = rest.trim_start();
                if !body.is_empty() {
                    let marker = format!("{open}{}{close}", &after_open[..digits_len]);
                    return Some((marker, body.to_string()));
                }
            }
        }
    }

    // 3) 数字序号：`1. ` / `1、` / `1) ` / `1）`
    let digits_len = t.chars().take_while(|c| c.is_ascii_digit()).count();
    if (1..=3).contains(&digits_len) {
        let rest = &t[digits_len..];
        for sep in [". ", "、", ") ", "）"] {
            if let Some(after) = rest.strip_prefix(sep) {
                let body = after.trim_start();
                if !body.is_empty() {
                    let marker = format!("{}{}", &t[..digits_len], sep.trim());
                    return Some((marker, body.to_string()));
                }
            }
        }
    }
    None
}

fn format_md_list_item(marker: &str, text: &str) -> String {
    if matches!(marker, "•" | "·" | "-" | "*" | "▪" | "◦") {
        return format!("- {text}");
    }
    let digits: String = marker.chars().filter(|c| c.is_ascii_digit()).collect();
    if !digits.is_empty() {
        return format!("{digits}. {text}");
    }
    format!("- {text}")
}

fn append_wrapped(dst: &mut String, piece: &str) {
    if dst.ends_with('-')
        && dst.len() >= 2
        && dst.chars().rev().nth(1).is_some_and(|c| c.is_ascii_alphabetic())
        && piece.chars().next().is_some_and(|c| c.is_ascii_lowercase())
    {
        dst.pop();
        dst.push_str(piece);
        return;
    }
    if needs_space(dst, piece) {
        dst.push(' ');
    }
    dst.push_str(piece);
}

fn needs_space(left: &str, right: &str) -> bool {
    let (Some(a), Some(b)) = (left.chars().last(), right.chars().next()) else {
        return false;
    };
    if a.is_whitespace() || b.is_whitespace() {
        return false;
    }
    !(is_cjk_or_fullwidth(a) || is_cjk_or_fullwidth(b))
}

fn is_cjk_or_fullwidth(c: char) -> bool {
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

fn ends_hard_sentence(s: &str) -> bool {
    s.trim_end()
        .chars()
        .last()
        .is_some_and(|c| matches!(c, '。' | '！' | '？' | '.' | '!' | '?' | '：' | ':'))
}

fn write_rtf_table(out: &mut String, grid: &TableGrid) {
    if grid.rows == 0 || grid.cols == 0 {
        return;
    }
    let col_w = (9000usize / grid.cols).max(720);
    for (ri, row) in grid.cells.iter().enumerate() {
        out.push_str("\\trowd\\trgaph108\\trleft0");
        for ci in 0..grid.cols {
            let right = (ci + 1) * col_w;
            out.push_str(&format!(
                "\\clbrdrt\\brdrs\\brdrw10\\clbrdrl\\brdrs\\brdrw10\\clbrdrb\\brdrs\\brdrw10\\clbrdrr\\brdrs\\brdrw10\\cellx{right}"
            ));
        }
        out.push('\n');
        for cell in row {
            let escaped = rtf_escape(cell);
            if ri == 0 {
                out.push_str(&format!("\\pard\\intbl\\f0\\b\\fs20 {escaped}\\b0\\cell"));
            } else {
                out.push_str(&format!("\\pard\\intbl\\f0\\fs20 {escaped}\\cell"));
            }
        }
        out.push_str("\\row\n");
    }
    out.push_str("\\pard\\sa120\\par\n");
}

/// 将任意 UTF-8 字符串转义为标准 RTF 1.0 文本（非 ASCII 字符转为有符号 16 位 `\uN?`）。
fn rtf_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '{' => out.push_str("\\{"),
            '}' => out.push_str("\\}"),
            '\n' => out.push_str("\\line "),
            '\r' => {}
            c if (0x20..=0x7E).contains(&(c as u32)) => out.push(c),
            c => {
                let mut buf = [0u16; 2];
                for &u in &*c.encode_utf16(&mut buf) {
                    let signed = u as i16;
                    out.push_str(&format!("\\u{signed}?"));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ocr::layout::reconstruct;
    use crate::ocr::rapid::build_char_boxes_weighted;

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
    fn recognizes_headings_lists_paragraphs_and_embedded_table() {
        // 中位正文行高 = 16px，H1 = 26px (>= 1.45*16)，H2 = 21px (>= 1.20*16)
        let lines = vec![
            mk_line("离线文档识别报告", 20.0, 10.0, 260.0, 36.0),
            mk_line("一、功能概述", 20.0, 52.0, 180.0, 73.0),
            mk_line("这是一段会被自动合并的中文", 20.0, 86.0, 280.0, 102.0),
            mk_line("正文段落，保持紧凑无空格。", 20.0, 108.0, 240.0, 124.0),
            mk_line("English wrapped sentence with", 20.0, 152.0, 280.0, 168.0),
            mk_line("automatic space insertion.", 20.0, 174.0, 250.0, 190.0),
            mk_line("• 第一条无序要点", 20.0, 214.0, 200.0, 230.0),
            mk_line("（1）第一条编号事项", 20.0, 236.0, 220.0, 252.0),
            mk_line("2、第二条编号事项", 20.0, 258.0, 220.0, 274.0),
            // 嵌入两行两列表格
            mk_line("指标", 20.0, 300.0, 80.0, 316.0),
            mk_line("数值", 180.0, 300.0, 240.0, 316.0),
            mk_line("耗时", 20.0, 324.0, 80.0, 340.0),
            mk_line("18ms", 180.0, 324.0, 240.0, 340.0),
        ];

        let doc = reconstruct(lines, vec![], "test".into(), 12, 420, 380);
        let sdoc = extract_document(&doc, None);

        assert_eq!(
            sdoc.blocks[0],
            DocBlock::Heading {
                level: 1,
                text: "离线文档识别报告".into()
            }
        );
        assert_eq!(
            sdoc.blocks[1],
            DocBlock::Heading {
                level: 2,
                text: "一、功能概述".into()
            }
        );
        assert_eq!(
            sdoc.blocks[2],
            DocBlock::Paragraph("这是一段会被自动合并的中文正文段落，保持紧凑无空格。".into())
        );
        assert_eq!(
            sdoc.blocks[3],
            DocBlock::Paragraph("English wrapped sentence with automatic space insertion.".into())
        );
        assert_eq!(
            sdoc.blocks[4],
            DocBlock::ListItem {
                marker: "•".into(),
                text: "第一条无序要点".into()
            }
        );
        assert_eq!(
            sdoc.blocks[5],
            DocBlock::ListItem {
                marker: "（1）".into(),
                text: "第一条编号事项".into()
            }
        );
        assert_eq!(
            sdoc.blocks[6],
            DocBlock::ListItem {
                marker: "2、".into(),
                text: "第二条编号事项".into()
            }
        );
        assert!(matches!(sdoc.blocks[7], DocBlock::Table(ref t) if t.rows == 2 && t.cols == 2));

        let md = sdoc.to_markdown();
        assert!(md.contains("# 离线文档识别报告"));
        assert!(md.contains("## 一、功能概述"));
        assert!(md.contains("- 第一条无序要点\n1. 第一条编号事项\n2. 第二条编号事项"));
        assert!(md.contains("| 指标 | 数值 |\n| --- | --- |\n| 耗时 | 18ms |"));

        let rtf = sdoc.to_rtf();
        assert!(rtf.starts_with("{\\rtf1\\ansi"));
        assert!(rtf.ends_with('}'));
        assert!(rtf.contains("\\u"), "RTF 应包含中文 Unicode 转义");
        assert!(rtf.contains("\\b\\fs36"), "RTF 应包含加粗大标题");
        assert!(rtf.contains("\\trowd") && rtf.contains("\\cell") && rtf.contains("\\row"));
    }
}
