// SPDX-License-Identifier: GPL-3.0-only
//! PixPin 级空间版面重建与智能段落合并：
//! 1) 递归纵沟切分多栏（双栏文档、侧边栏 + 主文、列表 + 详情等按栏顺读）；
//! 2) 视觉行聚类（同行左→右排序，区分紧密续接与表格宽列间距）；
//! 3) 智能段落合并（中英文混排无多余空格、英文自动补空格与连字符续词、尊重段间距/首行缩进/列表项）；
//! 4) 支持任意字符起止区间的「智能排版」或「保留原始换行」两种文本导出。

use super::columns::{
    RobustGapStats, annotate_visual_rows, compute_robust_gap_stats, count_forward_gap_samples,
    is_mutual_nearest_neighbor, is_vertical_cjk_block, log_height_ratio, median_line_height, normal_overlap_ratio,
    order_columns, ortho_overlap_ratio, project_line_normal, project_line_tangent, quad_baseline_angle,
};
use super::{OcrDocument, OcrLine, OcrParagraph, QrResult};
pub use crate::settings::tuning::PunctuationMode;

/// 字符位置指针：(行下标, 字符下标；`char_idx == line.chars.len()` 表示行末)。
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct CharPos {
    pub line: usize,
    pub ch: usize,
}

/// 复制文本时的排版与标点处理选项。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextFormatOpts {
    /// 合并同段软换行（中英文智能空格）。
    pub smart_merge: bool,
    /// 标点规范化模式（原样 / 半角 / 全角）。
    pub punctuation: PunctuationMode,
    /// 去除全部换行并按中英文规则平滑连接。
    pub strip_line_breaks: bool,
    /// 去除全部水平空格与制表符。
    pub strip_spaces: bool,
}

impl Default for TextFormatOpts {
    fn default() -> Self {
        Self {
            smart_merge: true,
            punctuation: PunctuationMode::Keep,
            strip_line_breaks: false,
            strip_spaces: false,
        }
    }
}

/// 对原始检测行执行多栏阅读排序与段落重建。
pub fn reconstruct(
    mut raw: Vec<OcrLine>,
    qrs: Vec<QrResult>,
    engine: String,
    elapsed_ms: u32,
    img_w: u32,
    img_h: u32,
) -> OcrDocument {
    if raw.is_empty() {
        return OcrDocument {
            lines: raw,
            paragraphs: Vec::new(),
            qrs,
            barcodes: Vec::new(),
            engine,
            elapsed_ms,
            img_w,
            img_h,
        };
    }

    let h_med = median_line_height(&raw);
    let mut indices: Vec<usize> = (0..raw.len()).collect();
    let ordered_idx = order_columns(&raw, &mut indices, h_med, 0);

    // 按排序结果重排，并按行内视觉关系聚类
    let mut lines: Vec<OcrLine> = ordered_idx.into_iter().map(|i| raw[i].clone()).collect();
    // 清除旧字段后再标注行间关系与段落
    raw.clear();
    annotate_visual_rows(&mut lines);
    let paragraphs = build_paragraphs(&mut lines, h_med);

    OcrDocument {
        lines,
        paragraphs,
        qrs,
        barcodes: Vec::new(),
        engine,
        elapsed_ms,
        img_w,
        img_h,
    }
}

/// 导出全文或指定字符区间的文本。
/// `smart_wrap = true` 合并同段软换行（中英文智能空格）；`false` 保留每一视觉行换行。
pub fn extract_text(doc: &OcrDocument, span: Option<(CharPos, CharPos)>, smart_wrap: bool) -> String {
    if doc.lines.is_empty() {
        let mut codes: Vec<&str> = doc.qrs.iter().map(|q| q.text.as_str()).collect();
        codes.extend(doc.barcodes.iter().map(|b| b.text.as_str()));
        return codes.join("\n");
    }
    let (start, end) = match span {
        Some((a, b)) if a <= b => (a, b),
        Some((a, b)) => (b, a),
        None => (
            CharPos { line: 0, ch: 0 },
            CharPos {
                line: doc.lines.len() - 1,
                ch: doc.lines[doc.lines.len() - 1].chars.len(),
            },
        ),
    };
    if start == end {
        return String::new();
    }

    let h_med = median_line_height(&doc.lines);
    let mut out = String::new();
    let mut prev_line: Option<usize> = None;

    for li in start.line..=end.line.min(doc.lines.len() - 1) {
        let line = &doc.lines[li];
        let c0 = if li == start.line { start.ch } else { 0 };
        let c1 = if li == end.line {
            end.ch.min(line.chars.len())
        } else {
            line.chars.len()
        };
        if c0 >= c1 {
            continue;
        }
        let b0 = line.chars[c0].byte_start;
        let b1 = line.chars[c1 - 1].byte_end;
        let piece = &line.text[b0..b1];
        if piece.is_empty() {
            continue;
        }

        if let Some(pl) = prev_line {
            let prev = &doc.lines[pl];
            if line.same_row_as_prev && pl + 1 == li {
                append_same_row(&mut out, piece, line.row_gap_px, h_med);
            } else if smart_wrap && line.paragraph == prev.paragraph {
                append_wrapped_line(&mut out, piece);
            } else {
                out.push('\n');
                out.push_str(piece);
            }
        } else {
            out.push_str(piece);
        }
        prev_line = Some(li);
    }
    out
}

/// 根据行距、页面稳健行距 z-score、互为最近邻、对数字高比、左对齐/首行缩进、句末标点与列表前缀构建逻辑段落（兼容倾斜行与竖排 CJK 列）。
fn build_paragraphs(lines: &mut [OcrLine], h_med: f32) -> Vec<OcrParagraph> {
    let all_idx: Vec<usize> = (0..lines.len()).collect();
    let is_vertical = is_vertical_cjk_block(lines, &all_idx);
    let use_adaptive_gap = !is_vertical && count_forward_gap_samples(lines, false) >= 3;
    let gap_stats = if use_adaptive_gap {
        compute_robust_gap_stats(lines, false)
    } else {
        RobustGapStats {
            median_gap: 32.0,
            mad_gap: 8.0,
        }
    };
    let mut paragraphs: Vec<OcrParagraph> = Vec::new();
    let mut cur_lines: Vec<usize> = Vec::new();
    let mut cur_row_indices: Vec<usize> = Vec::new();
    let mut cur_text = String::new();
    let mut cur_bbox = [0.0f32; 4];
    let mut row_left = 0.0f32;
    let mut row_right = 0.0f32;
    let mut row_bottom = 0.0f32;
    let mut row_h = h_med;
    let mut para_left = 0.0f32;
    let mut para_max_w = 0.0f32;
    let mut para_rows = 0usize;
    let mut prev_x_span = (0.0f32, 0.0f32);
    let mut prev_angle = 0.0f32;

    let flush =
        |paragraphs: &mut Vec<OcrParagraph>, cur_lines: &mut Vec<usize>, cur_text: &mut String, cur_bbox: [f32; 4]| {
            if !cur_lines.is_empty() {
                paragraphs.push(OcrParagraph {
                    lines: std::mem::take(cur_lines),
                    text: std::mem::take(cur_text),
                    bbox: cur_bbox,
                });
            }
        };

    for i in 0..lines.len() {
        let b = lines[i].bbox;
        let angle = quad_baseline_angle(&lines[i]);
        let tilted = !is_vertical && angle.abs().to_degrees() > 2.0;
        let (u0, u1) = if tilted {
            project_line_tangent(&lines[i], angle)
        } else {
            (b[0], b[2])
        };
        let (n0, n1) = if tilted {
            project_line_normal(&lines[i], angle)
        } else {
            (b[1], b[3])
        };
        let h = (n1 - n0).max(4.0);
        let text = lines[i].text.clone();
        let same_row = lines[i].same_row_as_prev;
        let row_gap = lines[i].row_gap_px;

        let merge = if cur_lines.is_empty() || same_row {
            true
        } else if is_vertical {
            // 竖排 CJK：仅当 X 区间明显重叠（处于同一竖列）且纵向间距紧凑时合并同段，换列则独立成段
            let same_col = normal_overlap_ratio(prev_x_span, (b[0], b[2])) >= 0.45;
            let col_w = (b[2] - b[0]).max(8.0);
            let vgap = b[1] - row_bottom;
            same_col && vgap >= -col_w * 0.4 && vgap <= col_w * 1.6
        } else {
            let use_shared_tilt =
                tilted && (angle - prev_angle).abs().to_degrees() <= 20.0 && !cur_row_indices.is_empty();
            let (vgap, cur_left_cmp, row_left_cmp, para_left_cmp) = if use_shared_tilt {
                let sc = prev_angle.cos() + angle.cos();
                let ss = prev_angle.sin() + angle.sin();
                let shared_theta = if sc.hypot(ss) > 1e-4 { ss.atan2(sc) } else { angle };
                let prev_bottom = cur_row_indices
                    .iter()
                    .map(|&p| project_line_normal(&lines[p], shared_theta).1)
                    .fold(f32::NEG_INFINITY, f32::max);
                let prev_left_s = cur_row_indices
                    .iter()
                    .map(|&p| project_line_tangent(&lines[p], shared_theta).0)
                    .fold(f32::INFINITY, f32::min);
                let para_left_s = cur_lines
                    .iter()
                    .skip(usize::from(para_rows > 1))
                    .map(|&p| project_line_tangent(&lines[p], shared_theta).0)
                    .fold(prev_left_s, f32::min);
                let cur_n0 = project_line_normal(&lines[i], shared_theta).0;
                let cur_u0 = project_line_tangent(&lines[i], shared_theta).0;
                (cur_n0 - prev_bottom, cur_u0, prev_left_s, para_left_s)
            } else {
                (b[1] - row_bottom, b[0], row_left, para_left)
            };
            let h_log_ratio = log_height_ratio(row_h, h);
            let mutual_nn = cur_row_indices
                .iter()
                .any(|&p| is_mutual_nearest_neighbor(lines, p, i, false));
            let disjoint_band = cur_row_indices
                .iter()
                .all(|&p| ortho_overlap_ratio(&lines[p], &lines[i], false) <= 0.1);
            let z = gap_stats.gap_zscore(vgap);
            let adaptive_gap_split = use_adaptive_gap && z > 1.8;
            let non_overlapping_y = vgap >= -row_h * 0.4;
            let base_close_y = non_overlapping_y && vgap <= row_h.max(h) * 0.90;
            let first_line_indent_return = para_rows == 1
                && (row_left_cmp - cur_left_cmp) > h_med * 0.6
                && (row_left_cmp - cur_left_cmp) <= h_med * 3.2;
            let aligned_left = (cur_left_cmp - para_left_cmp).abs() <= h_med * 1.4 || first_line_indent_return;
            let wide_aligned_left = (cur_left_cmp - para_left_cmp).abs() <= h_med * 0.8 || first_line_indent_return;
            let wide_leading_ok = use_adaptive_gap
                && non_overlapping_y
                && vgap <= row_h.max(h) * 3.0
                && z <= 1.2
                && mutual_nn
                && h_log_ratio < 0.25
                && wide_aligned_left;
            let spacing_and_edge_ok = ((base_close_y && aligned_left) || wide_leading_ok) && !adaptive_gap_split;
            let similar_font = h_log_ratio <= 0.30;
            let disjoint_non_mutual = !mutual_nn && disjoint_band;
            let prev_short_stop =
                ends_hard_sentence(&cur_text) && para_max_w > h_med * 6.0 && (row_right - row_left) < para_max_w * 0.78;
            let starts_bullet = looks_like_list_item(&text);
            spacing_and_edge_ok && similar_font && !disjoint_non_mutual && !prev_short_stop && !starts_bullet
        };

        if !merge {
            flush(&mut paragraphs, &mut cur_lines, &mut cur_text, cur_bbox);
            cur_row_indices.clear();
            para_rows = 0;
            para_max_w = 0.0;
        }

        let pid = paragraphs.len();
        lines[i].paragraph = pid;
        if cur_lines.is_empty() {
            cur_text.push_str(&text);
            cur_bbox = b;
            row_left = if tilted { u0 } else { b[0] };
            row_right = if tilted { u1 } else { b[2] };
            row_bottom = if tilted { n1 } else { b[3] };
            row_h = h;
            para_left = row_left;
            para_max_w = (row_right - row_left).max(0.0);
            para_rows = 1;
            prev_x_span = (b[0], b[2]);
            prev_angle = angle;
            cur_row_indices.clear();
            cur_row_indices.push(i);
        } else if same_row {
            append_same_row(&mut cur_text, &text, row_gap, h_med);
            cur_bbox = union_bbox(cur_bbox, b);
            row_right = row_right.max(if tilted { u1 } else { b[2] });
            row_bottom = row_bottom.max(if tilted { n1 } else { b[3] });
            para_max_w = para_max_w.max(row_right - row_left);
            prev_x_span = (prev_x_span.0.min(b[0]), prev_x_span.1.max(b[2]));
            prev_angle = angle;
            cur_row_indices.push(i);
        } else {
            append_wrapped_line(&mut cur_text, &text);
            cur_bbox = union_bbox(cur_bbox, b);
            let cur_left = if tilted { u0 } else { b[0] };
            let cur_right = if tilted { u1 } else { b[2] };
            if para_rows == 1 && cur_left < para_left {
                // 首行缩进修正：以正文第二行左缘作为段落基准左缘
                para_left = cur_left;
            }
            row_left = cur_left;
            row_right = cur_right;
            row_bottom = if tilted { n1 } else { b[3] };
            row_h = h;
            para_max_w = para_max_w.max((row_right - row_left).max(0.0));
            para_rows += 1;
            prev_x_span = (prev_x_span.0.min(b[0]), prev_x_span.1.max(b[2]));
            prev_angle = angle;
            cur_row_indices.clear();
            cur_row_indices.push(i);
        }
        cur_lines.push(i);
    }
    flush(&mut paragraphs, &mut cur_lines, &mut cur_text, cur_bbox);
    paragraphs
}

fn append_same_row(dst: &mut String, piece: &str, gap_px: f32, h_med: f32) {
    if gap_px > h_med * 2.0 {
        dst.push('\t');
    } else if gap_px > h_med * 0.45 || needs_space(dst, piece) {
        dst.push(' ');
    }
    dst.push_str(piece);
}

fn append_wrapped_line(dst: &mut String, piece: &str) {
    // 英文断词连字符：如 "config-\nuration" → "configuration"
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

/// 仅当两侧都是 ASCII 字母或数字边界时补空格；
/// 避免折行代码（`foo(` + `bar`）与 URL（`https://a/` + `b`）被插入多余空格。
fn needs_space(left: &str, right: &str) -> bool {
    let (Some(a), Some(b)) = (left.chars().last(), right.chars().next()) else {
        return false;
    };
    a.is_ascii_alphanumeric() && b.is_ascii_alphanumeric()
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
    let trimmed = s.trim_end();
    let Some(last) = trimmed.chars().last() else {
        return false;
    };
    if matches!(last, '。' | '！' | '？' | '!' | '?' | '：' | ':') {
        return true;
    }
    if last != '.' {
        return false;
    }
    if trimmed.ends_with("..") {
        return false;
    }
    let tok = trailing_dot_token(trimmed);
    let stem = &tok[..tok.len().saturating_sub(1)];
    if stem.is_empty() {
        let before = trimmed[..trimmed.len() - tok.len()].chars().last();
        return before.is_some_and(|c| !c.is_whitespace() && c != '.');
    }
    // 小数/版本号保护（如 `v1.2.`、`3.14.`、`v1.`、`3.`）与英文缩写保护（如 `Fig.`、`e.g.`、`Dr.`）
    !(is_decimal_or_version_stem(stem) || is_abbrev_stem(stem))
}

fn trailing_dot_token(trimmed: &str) -> &str {
    let bytes = trimmed.as_bytes();
    let mut start = bytes.len();
    while start > 0 {
        let b = bytes[start - 1];
        if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-') {
            start -= 1;
        } else {
            break;
        }
    }
    &trimmed[start..]
}

fn is_decimal_or_version_stem(stem: &str) -> bool {
    if stem.contains('.') && stem.bytes().any(|b| b.is_ascii_digit()) {
        return true;
    }
    if stem.len() <= 2 && stem.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    let rest = stem.strip_prefix(['v', 'V']);
    rest.is_some_and(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
}

fn is_abbrev_stem(stem: &str) -> bool {
    if stem.len() == 1 && stem.bytes().all(|b| b.is_ascii_alphabetic()) {
        return true;
    }
    if stem.contains('.') && stem.bytes().all(|b| b.is_ascii_alphabetic() || b == b'.') {
        return true;
    }
    matches!(
        stem.to_ascii_lowercase().as_str(),
        "fig"
            | "eq"
            | "no"
            | "dr"
            | "mr"
            | "mrs"
            | "ms"
            | "prof"
            | "vs"
            | "etc"
            | "vol"
            | "sec"
            | "ref"
            | "ch"
            | "inc"
            | "ltd"
            | "st"
            | "jr"
            | "sr"
            | "al"
            | "approx"
            | "min"
            | "max"
            | "ver"
    )
}

fn looks_like_list_item(s: &str) -> bool {
    let t = s.trim_start();
    if t.starts_with("- ") || t.starts_with("• ") || t.starts_with("· ") || t.starts_with("* ") {
        return true;
    }
    let digits = t.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits > 0 && digits <= 3 {
        let rest = &t[digits..];
        if rest.starts_with(". ") || rest.starts_with("、") || rest.starts_with(") ") {
            return true;
        }
    }
    false
}

fn union_bbox(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

/// 按给定排版选项导出全文或选区文本（智能合并、标点规范化、去换行、去空格）。
pub fn format_text(doc: &OcrDocument, range: Option<(CharPos, CharPos)>, opts: TextFormatOpts) -> String {
    let mut text = extract_text(doc, range, opts.smart_merge);
    text = normalize_punctuation(&text, opts.punctuation);
    if opts.strip_line_breaks {
        text = strip_line_breaks_smart(&text);
    }
    if opts.strip_spaces {
        text = text
            .chars()
            .filter(|&c| !matches!(c, ' ' | '\t' | '\u{3000}'))
            .collect();
    }
    text
}

/// 对结构化 Markdown 应用标点规范化与可选去空格（保留行首标题/列表/引用语法空格）。
pub fn format_markdown(md: &str, punctuation: PunctuationMode, strip_spaces: bool) -> String {
    let mut text = normalize_punctuation(md, punctuation);
    if strip_spaces {
        text = text
            .lines()
            .map(strip_spaces_preserving_md_prefix)
            .collect::<Vec<_>>()
            .join("\n");
    }
    text
}

fn strip_spaces_preserving_md_prefix(line: &str) -> String {
    let prefix_len = markdown_prefix_len(line);
    let (prefix, rest) = line.split_at(prefix_len);
    let mut out = String::with_capacity(line.len());
    out.push_str(prefix);
    for c in rest.chars() {
        if !matches!(c, ' ' | '\t' | '\u{3000}') {
            out.push(c);
        }
    }
    out
}

fn markdown_prefix_len(line: &str) -> usize {
    let bytes = line.as_bytes();
    let hashes = bytes.iter().take_while(|&&b| b == b'#').count();
    if (1..=6).contains(&hashes) && bytes.get(hashes) == Some(&b' ') {
        return hashes + 1;
    }
    if line.starts_with("> ") || line.starts_with("- ") || line.starts_with("* ") || line.starts_with("+ ") {
        return 2;
    }
    let digits = bytes.iter().take_while(|&&b| b.is_ascii_digit()).count();
    if (1..=3).contains(&digits) && line[digits..].starts_with(". ") {
        return digits + 2;
    }
    0
}

/// 3 档上下文感知标点规范化：
/// - `Keep`：原样保留；
/// - `HalfWidth`：将全角与中文标点转为半角（含引号、书名号、方括号、顿号/句号与连续省略号），保护 URL、邮箱与 Windows 路径；
/// - `FullWidth`：将紧邻中日韩字符的半角 `,.;:!?()` 规范化为全角，同时保留 URL、邮箱、Windows 路径、小数/版本号、时间、列表序号与代码调用原样。
pub fn normalize_punctuation(text: &str, mode: PunctuationMode) -> String {
    if mode == PunctuationMode::Keep || text.is_empty() {
        return text.to_string();
    }
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let n = chars.len();
    let protected = find_protected_mask(text, &chars);

    if mode == PunctuationMode::HalfWidth {
        let mut out = String::with_capacity(text.len());
        for i in 0..n {
            let ch = chars[i].1;
            if protected[i] {
                out.push(ch);
                continue;
            }
            if ch == '…' {
                if i == 0 || chars[i - 1].1 != '…' || protected[i - 1] {
                    out.push_str("...");
                }
                continue;
            }
            let mapped = match ch {
                '，' | '、' => ',',
                '。' => '.',
                '；' => ';',
                '：' => ':',
                '！' => '!',
                '？' => '?',
                '（' => '(',
                '）' => ')',
                '“' | '”' => '"',
                '‘' | '’' => '\'',
                '《' => '<',
                '》' => '>',
                '【' | '〔' | '［' => '[',
                '】' | '〕' | '］' => ']',
                '｛' => '{',
                '｝' => '}',
                '～' => '~',
                _ => ch,
            };
            out.push(mapped);
        }
        return out;
    }

    let paren_fullwidth = decide_paren_fullwidth(&chars, &protected);

    let mut out = String::with_capacity(text.len() + 16);
    for i in 0..n {
        let ch = chars[i].1;
        if protected[i] {
            out.push(ch);
            continue;
        }
        let prev = if i > 0 { Some(chars[i - 1].1) } else { None };
        let next = if i + 1 < n { Some(chars[i + 1].1) } else { None };
        let prev_is_cjk_trigger =
            prev.is_some_and(is_cjk_punct_trigger) || (i > 0 && prev == Some(')') && paren_fullwidth[i - 1]);

        let replaced = match ch {
            '(' if paren_fullwidth[i] => '（',
            ')' if paren_fullwidth[i] => '）',
            ',' => {
                let between_digits =
                    prev.is_some_and(|c| c.is_ascii_digit()) && next.is_some_and(|c| c.is_ascii_digit());
                let next_ns = next_non_space_same_line(&chars, i);
                if !between_digits
                    && (prev_is_cjk_trigger || next.is_some_and(is_cjk_script) || next_ns.is_some_and(is_cjk_script))
                {
                    '，'
                } else {
                    ','
                }
            }
            '.' => {
                let repeated = prev == Some('.') || next == Some('.');
                let between_digits =
                    prev.is_some_and(|c| c.is_ascii_digit()) && next.is_some_and(|c| c.is_ascii_digit());
                let before_ascii_word = next.is_some_and(|c| c.is_ascii_alphanumeric());
                if !repeated && !between_digits && !before_ascii_word && prev_is_cjk_trigger {
                    '。'
                } else {
                    '.'
                }
            }
            ';' => {
                if prev_is_cjk_trigger || next.is_some_and(is_cjk_script) {
                    '；'
                } else {
                    ';'
                }
            }
            ':' => {
                let double_colon = prev == Some(':') || next == Some(':');
                let between_digits =
                    prev.is_some_and(|c| c.is_ascii_digit()) && next.is_some_and(|c| c.is_ascii_digit());
                let url_scheme = i + 2 < n && chars[i + 1].1 == '/' && chars[i + 2].1 == '/';
                if !double_colon && !between_digits && !url_scheme && prev_is_cjk_trigger {
                    '：'
                } else {
                    ':'
                }
            }
            '!' => {
                if next != Some('=') && prev_is_cjk_trigger {
                    '！'
                } else {
                    '!'
                }
            }
            '?' => {
                let op = prev == Some('?') || matches!(next, Some('?' | ':'));
                if !op && prev_is_cjk_trigger { '？' } else { '?' }
            }
            _ => ch,
        };
        out.push(replaced);
    }
    out
}

fn find_protected_mask(text: &str, chars: &[(usize, char)]) -> Vec<bool> {
    let n = chars.len();
    let mut mask = vec![false; n];

    // 1) 保护 URL（含半角 http://、https://、ftp://、www. 与 OCR 常见全角误识 ：//、www。）
    let mut i = 0usize;
    while i < n {
        let rest = &text[chars[i].0..];
        let prefix_chars = if rest.starts_with("https://") || rest.starts_with("https：//") {
            Some(8)
        } else if rest.starts_with("http://") || rest.starts_with("http：//") {
            Some(7)
        } else if rest.starts_with("ftp://") || rest.starts_with("ftp：//") {
            Some(6)
        } else if (rest.starts_with("www.") || rest.starts_with("www。"))
            && (i == 0 || !chars[i - 1].1.is_ascii_alphanumeric())
        {
            Some(4)
        } else {
            None
        };
        if let Some(plen) = prefix_chars {
            let mut j = (i + plen).min(n);
            while j < n {
                let c = chars[j].1;
                if c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>') {
                    break;
                }
                if is_cjk_or_fullwidth(c) {
                    let ocr_host_punct = matches!(c, '。' | '：')
                        && j + 1 < n
                        && (chars[j + 1].1.is_ascii_alphanumeric() || chars[j + 1].1 == '/');
                    if !ocr_host_punct {
                        break;
                    }
                }
                j += 1;
            }
            // 不吞掉 URL 末尾独立的句末标点
            while j > i + plen
                && matches!(
                    chars[j - 1].1,
                    ',' | '.' | ';' | ':' | '!' | '?' | '，' | '。' | '；' | '：' | '！' | '？'
                )
            {
                j -= 1;
            }
            // 剥离末尾未配对的闭括号
            while j > i + plen && matches!(chars[j - 1].1, ')' | ']') {
                let open = if chars[j - 1].1 == ')' { '(' } else { '[' };
                let close = chars[j - 1].1;
                let opens = chars[i..j].iter().filter(|(_, c)| *c == open).count();
                let closes = chars[i..j].iter().filter(|(_, c)| *c == close).count();
                if closes > opens {
                    j -= 1;
                } else {
                    break;
                }
            }
            for slot in &mut mask[i..j] {
                *slot = true;
            }
            i = j.max(i + 1);
        } else {
            i += 1;
        }
    }

    // 2) 保护电子邮箱（含半角 local@domain.tld 与 OCR 全角 local＠domain.tld / local＠domain。tld）
    for at in 0..n {
        if !matches!(chars[at].1, '@' | '＠') || mask[at] {
            continue;
        }
        let mut l = at;
        while l > 0 && (chars[l - 1].1.is_ascii_alphanumeric() || matches!(chars[l - 1].1, '.' | '_' | '%' | '+' | '-'))
        {
            l -= 1;
        }
        let mut r = at + 1;
        while r < n {
            let c = chars[r].1;
            let ocr_dot = c == '。' && r + 1 < n && chars[r + 1].1.is_ascii_alphanumeric();
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-') || ocr_dot {
                r += 1;
            } else {
                break;
            }
        }
        while r > at + 1 && matches!(chars[r - 1].1, '.' | '-' | '。') {
            r -= 1;
        }
        if l < at && r > at + 2 && chars[at + 1..r].iter().any(|(_, c)| matches!(*c, '.' | '。')) {
            for slot in &mut mask[l..r] {
                *slot = true;
            }
        }
    }

    // 3) 保护 Windows 路径（`C:\...` 与 OCR 全角冒号 `C：\...`）
    let mut p = 0usize;
    while p + 2 < n {
        if !mask[p]
            && chars[p].1.is_ascii_alphabetic()
            && matches!(chars[p + 1].1, ':' | '：')
            && chars[p + 2].1 == '\\'
            && (p == 0 || !chars[p - 1].1.is_ascii_alphanumeric())
        {
            let mut j = p + 3;
            while j < n {
                let c = chars[j].1;
                if c.is_whitespace()
                    || matches!(
                        c,
                        '"' | '\'' | '<' | '>' | '|' | '?' | '*' | '，' | '。' | '；' | '：' | '！' | '？'
                    )
                {
                    break;
                }
                j += 1;
            }
            while j > p + 3 && matches!(chars[j - 1].1, ',' | '.' | ';' | ':' | '!' | '?') {
                j -= 1;
            }
            while j > p + 3 && matches!(chars[j - 1].1, ')' | ']' | '）' | '】') {
                let close = chars[j - 1].1;
                let open = match close {
                    ')' => '(',
                    ']' => '[',
                    '）' => '（',
                    _ => '【',
                };
                let opens = chars[p..j].iter().filter(|(_, c)| *c == open).count();
                let closes = chars[p..j].iter().filter(|(_, c)| *c == close).count();
                if closes > opens {
                    j -= 1;
                } else {
                    break;
                }
            }
            for slot in &mut mask[p..j] {
                *slot = true;
            }
            p = j.max(p + 1);
        } else {
            p += 1;
        }
    }

    mask
}

fn decide_paren_fullwidth(chars: &[(usize, char)], protected: &[bool]) -> Vec<bool> {
    let n = chars.len();
    let mut convert = vec![false; n];
    let mut stack: Vec<usize> = Vec::new();
    let mut matched = vec![false; n];

    for i in 0..n {
        if protected[i] {
            continue;
        }
        match chars[i].1 {
            '(' => stack.push(i),
            ')' => {
                if let Some(open) = stack.pop() {
                    matched[open] = true;
                    matched[i] = true;
                    let inner_has_cjk = chars[open + 1..i].iter().any(|(_, c)| is_cjk_script(*c));
                    let before_is_ident =
                        open > 0 && (chars[open - 1].1.is_ascii_alphanumeric() || chars[open - 1].1 == '_');
                    let before_is_cjk = open > 0 && is_cjk_punct_trigger(chars[open - 1].1);
                    let after_is_cjk = i + 1 < n && is_cjk_script(chars[i + 1].1);
                    let use_full = if before_is_ident && !inner_has_cjk {
                        false
                    } else {
                        inner_has_cjk || before_is_cjk || after_is_cjk
                    };
                    if use_full {
                        convert[open] = true;
                        convert[i] = true;
                    }
                }
            }
            _ => {}
        }
    }

    // 未配对的单边括号仅在直接紧邻 CJK 字符时规范化
    for i in 0..n {
        if protected[i] || matched[i] || !matches!(chars[i].1, '(' | ')') {
            continue;
        }
        let prev_cjk = i > 0 && is_cjk_script(chars[i - 1].1);
        let next_cjk = i + 1 < n && is_cjk_script(chars[i + 1].1);
        if prev_cjk || next_cjk {
            convert[i] = true;
        }
    }
    convert
}

fn next_non_space_same_line(chars: &[(usize, char)], i: usize) -> Option<char> {
    for &(_, c) in &chars[i + 1..] {
        if c == '\n' || c == '\r' {
            return None;
        }
        if !matches!(c, ' ' | '\t') {
            return Some(c);
        }
    }
    None
}

fn is_cjk_script(c: char) -> bool {
    matches!(
        c as u32,
        0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF
    )
}

fn is_cjk_punct_trigger(c: char) -> bool {
    is_cjk_script(c) || matches!(c, '）' | '】' | '》' | '」' | '』' | '”' | '’')
}

fn strip_line_breaks_smart(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for raw_line in text.lines() {
        let part = raw_line.trim();
        if part.is_empty() {
            continue;
        }
        if out.is_empty() {
            out.push_str(part);
        } else {
            append_wrapped_line(&mut out, part);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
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
    fn merges_cjk_wrapped_lines_without_spurious_spaces() {
        let lines = vec![
            mk_line("这是一段被折行的中文", 20.0, 20.0, 260.0, 40.0),
            mk_line("段落，合并后不应出现空格。", 20.0, 46.0, 220.0, 66.0),
            // 较大段间距开启第二段
            mk_line("第二段从这里开始。", 20.0, 100.0, 180.0, 120.0),
        ];
        let doc = reconstruct(lines, vec![], "test".into(), 10, 400, 200);
        assert_eq!(doc.paragraphs.len(), 2);
        assert_eq!(
            extract_text(&doc, None, true),
            "这是一段被折行的中文段落，合并后不应出现空格。\n第二段从这里开始。"
        );
        assert_eq!(
            extract_text(&doc, None, false),
            "这是一段被折行的中文\n段落，合并后不应出现空格。\n第二段从这里开始。"
        );
    }

    #[test]
    fn joins_english_words_with_space_and_dehyphenates() {
        let lines = vec![
            mk_line("Hello world from", 20.0, 20.0, 200.0, 38.0),
            mk_line("local config-", 20.0, 42.0, 170.0, 60.0),
            mk_line("uration engine.", 20.0, 64.0, 180.0, 82.0),
        ];
        let doc = reconstruct(lines, vec![], "test".into(), 10, 400, 200);
        assert_eq!(
            extract_text(&doc, None, true),
            "Hello world from local configuration engine."
        );
    }

    #[test]
    fn two_column_layout_reads_left_column_then_right_column() {
        let lines = vec![
            mk_line("右栏第一行", 340.0, 20.0, 500.0, 40.0),
            mk_line("左栏第一行", 20.0, 20.0, 180.0, 40.0),
            mk_line("右栏第二行", 340.0, 52.0, 500.0, 72.0),
            mk_line("左栏第二行", 20.0, 52.0, 180.0, 72.0),
        ];
        let doc = reconstruct(lines, vec![], "test".into(), 10, 600, 200);
        let texts: Vec<&str> = doc.lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, vec!["左栏第一行", "左栏第二行", "右栏第一行", "右栏第二行"]);
    }

    #[test]
    fn extracts_partial_char_span_cleanly() {
        let lines = vec![
            mk_line("你好世界", 20.0, 20.0, 120.0, 40.0),
            mk_line("Rust真快", 20.0, 44.0, 140.0, 64.0),
        ];
        let doc = reconstruct(lines, vec![], "test".into(), 10, 300, 200);
        let s = extract_text(
            &doc,
            Some((CharPos { line: 0, ch: 2 }, CharPos { line: 1, ch: 4 })),
            true,
        );
        assert_eq!(s, "世界Rust");
    }

    #[test]
    fn normalizes_cjk_punctuation_while_preserving_urls_decimals_and_code() {
        assert_eq!(
            normalize_punctuation("你好,世界!这是测试;对吗?价格:3.14元(含税).", PunctuationMode::Keep),
            "你好,世界!这是测试;对吗?价格:3.14元(含税)."
        );
        assert_eq!(
            normalize_punctuation("你好,世界!这是测试;对吗?价格:3.14元(含税).", PunctuationMode::FullWidth),
            "你好，世界！这是测试；对吗？价格：3.14元（含税）。"
        );
        assert_eq!(
            normalize_punctuation(
                "详见 https://loupe.local/demo?a=1&b=2, 谢谢!",
                PunctuationMode::FullWidth
            ),
            "详见 https://loupe.local/demo?a=1&b=2， 谢谢！"
        );
        assert_eq!(
            normalize_punctuation("Hello, world! Version 3.14 (beta).", PunctuationMode::FullWidth),
            "Hello, world! Version 3.14 (beta)."
        );
        assert_eq!(
            normalize_punctuation("调用 foo(a, b) 返回 ocr::table, 时间 12:30", PunctuationMode::FullWidth),
            "调用 foo(a, b) 返回 ocr::table， 时间 12:30"
        );
        assert_eq!(
            normalize_punctuation("1. 第一项\n2. 邮箱 dev@loupe.local", PunctuationMode::FullWidth),
            "1. 第一项\n2. 邮箱 dev@loupe.local"
        );
    }

    #[test]
    fn halfwidth_mapping_and_windows_path_and_fullwidth_url_protection() {
        assert_eq!(
            normalize_punctuation(
                "“你好”与‘世界’：《书名》【注】〔补〕甲、乙。等等……完了！",
                PunctuationMode::HalfWidth
            ),
            "\"你好\"与'世界':<书名>[注][补]甲,乙.等等...完了!"
        );
        assert_eq!(
            normalize_punctuation("单省略…与双省略……均收敛", PunctuationMode::HalfWidth),
            "单省略...与双省略...均收敛"
        );
        // Windows 路径保护（含半角 `:\`、全角 `：\` 与路径内紧邻中文的逗号/括号）
        assert_eq!(
            normalize_punctuation(
                "路径: C:\\Users\\中文\\测试,1.txt, 打开 D：\\目录\\结果.log, 完成!",
                PunctuationMode::FullWidth
            ),
            "路径： C:\\Users\\中文\\测试,1.txt， 打开 D：\\目录\\结果.log， 完成！"
        );
        assert_eq!(
            normalize_punctuation("打开 C:\\文档\\报告（终版）.docx，完成！", PunctuationMode::HalfWidth),
            "打开 C:\\文档\\报告（终版）.docx,完成!"
        );
        // 全角 OCR 误识的 URL 与邮箱受保护，不破坏内部符号，外部正常规范化
        let mixed = "详见 https：//loupe.local/demo?a=1, 访问 www。example.com/a?x=1, 联系 dev＠loupe.local, 谢谢!";
        assert_eq!(
            normalize_punctuation(mixed, PunctuationMode::FullWidth),
            "详见 https：//loupe.local/demo?a=1， 访问 www。example.com/a?x=1， 联系 dev＠loupe.local， 谢谢！"
        );
        // 核验受保护掩码确实覆盖了 `：//`、`www。`、`＠` 与 `：\`
        let chars: Vec<(usize, char)> = mixed.char_indices().collect();
        let mask = find_protected_mask(mixed, &chars);
        let protected_text: String = chars
            .iter()
            .enumerate()
            .filter(|(i, _)| mask[*i])
            .map(|(_, (_, c))| *c)
            .collect();
        assert!(protected_text.contains("https：//loupe.local/demo?a=1"));
        assert!(protected_text.contains("www。example.com/a?x=1"));
        assert!(protected_text.contains("dev＠loupe.local"));
    }

    #[test]
    fn ends_hard_sentence_guards_versions_decimals_and_abbreviations() {
        assert!(ends_hard_sentence("Hello world."));
        assert!(ends_hard_sentence("这是一句话。"));
        assert!(ends_hard_sentence("你好."));
        assert!(!ends_hard_sentence("Release v1.2"));
        assert!(!ends_hard_sentence("Release v1.2."));
        assert!(!ends_hard_sentence("Value 3.14"));
        assert!(!ends_hard_sentence("Value 3.14."));
        assert!(!ends_hard_sentence("See Fig."));
        assert!(!ends_hard_sentence("见Fig."));
        assert!(!ends_hard_sentence("Step 3."));
        assert!(!ends_hard_sentence("e.g."));
        assert!(!ends_hard_sentence("Wait..."));

        // 段落重建：短行以 `Fig.` 或 `v1.2.` 结尾时不应提前断段
        let lines = vec![
            mk_line(
                "Please check the architecture overview in detail",
                20.0,
                20.0,
                320.0,
                38.0,
            ),
            mk_line("shown in Fig.", 20.0, 42.0, 120.0, 60.0),
            mk_line("for the complete pipeline.", 20.0, 64.0, 210.0, 82.0),
        ];
        let doc = reconstruct(lines, vec![], "test".into(), 5, 400, 140);
        assert_eq!(doc.paragraphs.len(), 1);
    }

    #[test]
    fn narrowed_needs_space_avoids_breaking_wrapped_code_and_urls() {
        assert!(needs_space("Hello", "world"));
        assert!(needs_space("ver2", "beta"));
        assert!(!needs_space("foo(", "bar"));
        assert!(!needs_space("https://a/", "b"));
        assert!(!needs_space("https://a?", "k=1"));
        assert!(!needs_space("中文", "Rust"));

        let lines = vec![
            mk_line("call foo(", 20.0, 20.0, 120.0, 38.0),
            mk_line("bar) and https://a/", 20.0, 42.0, 200.0, 60.0),
            mk_line("b/c", 20.0, 64.0, 60.0, 82.0),
        ];
        let doc = reconstruct(lines, vec![], "test".into(), 5, 300, 140);
        assert_eq!(extract_text(&doc, None, true), "call foo(bar) and https://a/b/c");
    }

    #[test]
    fn formats_text_with_strip_line_breaks_and_strip_spaces() {
        let lines = vec![
            mk_line("第一段,测试.", 20.0, 20.0, 200.0, 40.0),
            mk_line("第二段 含空格", 20.0, 90.0, 200.0, 110.0),
        ];
        let doc = reconstruct(lines, vec![], "test".into(), 5, 300, 160);

        let no_breaks = format_text(
            &doc,
            None,
            TextFormatOpts {
                smart_merge: true,
                punctuation: PunctuationMode::FullWidth,
                strip_line_breaks: true,
                strip_spaces: false,
            },
        );
        assert_eq!(no_breaks, "第一段，测试。第二段 含空格");

        let no_spaces = format_text(
            &doc,
            None,
            TextFormatOpts {
                smart_merge: true,
                punctuation: PunctuationMode::Keep,
                strip_line_breaks: true,
                strip_spaces: true,
            },
        );
        assert_eq!(no_spaces, "第一段,测试.第二段含空格");

        let md = format_markdown("# 标 题,测 试\n- 列 表 项。", PunctuationMode::HalfWidth, true);
        assert_eq!(md, "# 标题,测试\n- 列表项.");
    }

    /// 构造绕原点顺时针旋转 `angle_deg` 度的倾斜文本行（基线方向 `(cos θ, sin θ)`）。
    fn mk_tilted_line(text: &str, u0: f32, u1: f32, n0: f32, n1: f32, angle_deg: f32) -> OcrLine {
        let th = angle_deg.to_radians();
        let (c, s) = (th.cos(), th.sin());
        let to_xy = |u: f32, n: f32| [u * c - n * s, u * s + n * c];
        let quad = [to_xy(u0, n0), to_xy(u1, n0), to_xy(u1, n1), to_xy(u0, n1)];
        let x0 = quad.iter().map(|p| p[0]).fold(f32::INFINITY, f32::min);
        let y0 = quad.iter().map(|p| p[1]).fold(f32::INFINITY, f32::min);
        let x1 = quad.iter().map(|p| p[0]).fold(f32::NEG_INFINITY, f32::max);
        let y1 = quad.iter().map(|p| p[1]).fold(f32::NEG_INFINITY, f32::max);
        let bbox = [x0, y0, x1, y1];
        OcrLine {
            text: text.to_string(),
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
    fn tilted_15_deg_lines_cluster_by_normal_projection_and_keep_reading_order() {
        // 15° 倾斜的两行四段收据/幻灯片文本：
        // 行 1 右段在轴对齐 Y 上甚至低于行 2 左段，传统 Y 重叠会彻底错乱；
        // 法线投影（夹角 <= 20° 且法线重叠 >= 50%）应准确聚为两行并保持左到右阅读顺序。
        let deg = 15.0;
        let r1_left = mk_tilted_line("商品名称", 20.0, 120.0, 40.0, 58.0, deg);
        let r1_right = mk_tilted_line("单价28元", 136.0, 236.0, 41.0, 59.0, deg);
        let r2_left = mk_tilted_line("拿铁咖啡", 20.0, 120.0, 66.0, 84.0, deg);
        let r2_right = mk_tilted_line("实付28元", 136.0, 236.0, 67.0, 85.0, deg);

        // 验证传统轴对齐 Y 确实错位：行 1 右段中心 Y > 行 2 左段中心 Y
        let cy = |l: &OcrLine| (l.bbox[1] + l.bbox[3]) * 0.5;
        assert!(cy(&r1_right) > cy(&r2_left), "构造用例应触发轴对齐 Y 错位");

        // 打乱输入顺序
        let doc = reconstruct(
            vec![r2_right, r1_right, r2_left, r1_left],
            vec![],
            "test".into(),
            8,
            400,
            240,
        );
        let texts: Vec<&str> = doc.lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, vec!["商品名称", "单价28元", "拿铁咖啡", "实付28元"]);
        assert!(doc.lines[1].same_row_as_prev, "行 1 右段应标记为同行续接");
        assert!(!doc.lines[2].same_row_as_prev, "行 2 左段应开启新视觉行");
        assert!(doc.lines[3].same_row_as_prev, "行 2 右段应标记为同行续接");

        // 夹角差 > 20°（如 0° 与 35°）即使位置相近也不得合并进同一视觉行
        let flat = mk_tilted_line("水平段", 20.0, 100.0, 40.0, 58.0, 0.0);
        let steep = mk_tilted_line("大倾角段", 110.0, 190.0, 40.0, 58.0, 35.0);
        assert!(
            !super::super::columns::same_tilted_row(&flat, &steep),
            "倾角差 35° 超过 20° 阈值，不应归同行"
        );
    }

    #[test]
    fn vertical_cjk_three_columns_read_right_to_left_top_to_bottom() {
        // 3 列传统竖排中文（每行高宽比 h/w = 90/24 = 3.75 > 1.4），每列含上下两段，故意打乱输入序：
        // 右列 x=240..264，中列 x=160..184，左列 x=80..104
        let lines = vec![
            mk_line("处处闻啼鸟", 160.0, 120.0, 184.0, 210.0), // 中列下
            mk_line("花落知多少", 80.0, 120.0, 104.0, 210.0),  // 左列下
            mk_line("春眠不觉晓", 240.0, 20.0, 264.0, 110.0),  // 右列上
            mk_line("夜来风雨声", 80.0, 20.0, 104.0, 110.0),   // 左列上
            mk_line("孟浩然诗作", 160.0, 20.0, 184.0, 110.0),  // 中列上
            mk_line("唐代五绝篇", 240.0, 120.0, 264.0, 210.0), // 右列下
        ];
        let doc = reconstruct(lines, vec![], "test".into(), 9, 320, 260);
        let texts: Vec<&str> = doc.lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(
            texts,
            vec![
                "春眠不觉晓",
                "唐代五绝篇",
                "孟浩然诗作",
                "处处闻啼鸟",
                "夜来风雨声",
                "花落知多少",
            ]
        );
        assert!(
            doc.lines.iter().all(|l| !l.same_row_as_prev),
            "竖排 CJK 列不应被错误标记为横排同行"
        );
        assert_eq!(doc.paragraphs.len(), 3, "三列竖排文本应形成 3 个列段落");
    }

    #[test]
    fn reconstruct_merges_double_spaced_academic_paragraph() {
        // 双倍行距 4 行学术段落：字高 16px、行距 22px（超过固定 0.90*h=14.4px），
        // 页面稳健行距中位数 22px、z-score = 0.0 <= 1.2 且互为最近邻，应合并为 1 个干净段落。
        let lines = vec![
            mk_line(
                "Double-spaced academic papers frequently exhibit",
                40.0,
                20.0,
                440.0,
                36.0,
            ),
            mk_line("generous vertical leading that exceeds naive", 40.0, 58.0, 430.0, 74.0),
            mk_line(
                "fixed line-height multiples yet still belongs",
                40.0,
                96.0,
                435.0,
                112.0,
            ),
            mk_line("to a single coherent body paragraph.", 40.0, 134.0, 340.0, 150.0),
        ];
        let doc = reconstruct(lines, vec![], "test".into(), 6, 520, 200);
        assert_eq!(doc.paragraphs.len(), 1, "双倍行距 4 行正文应合并为 1 段");
        assert_eq!(
            extract_text(&doc, None, true),
            "Double-spaced academic papers frequently exhibit generous vertical leading that exceeds naive fixed line-height multiples yet still belongs to a single coherent body paragraph."
        );
    }

    #[test]
    fn reconstruct_splits_paragraphs_when_gap_exceeds_page_median_zscore() {
        // 场景 1：紧排大字号（字高 24px，段内行距 4px，段间距 20px < 0.90*24=21.6px），
        // 仅凭固定倍率会误合并，但页面稳健中位数 4px、MAD 下限 8px，z=(20-4)/8=2.0 > 1.8，应切分两段。
        let tight = vec![
            mk_line("第一段第一行紧凑排版正文", 20.0, 20.0, 320.0, 44.0),
            mk_line("第一段第二行继续紧密折行", 20.0, 48.0, 310.0, 72.0),
            mk_line("第一段第三行收束前文内容", 20.0, 76.0, 300.0, 100.0),
            mk_line("第二段首行在明显大于页面中位", 20.0, 120.0, 320.0, 144.0),
            mk_line("行距的空隙之后独立展开", 20.0, 148.0, 300.0, 172.0),
            mk_line("并与本段后续行合并在一起。", 20.0, 176.0, 290.0, 200.0),
        ];
        let doc_tight = reconstruct(tight, vec![], "test".into(), 6, 400, 240);
        assert_eq!(doc_tight.paragraphs.len(), 2, "紧排两段经 z-score > 1.8 应切分为 2 段");
        assert_eq!(doc_tight.paragraphs[0].lines, vec![0, 1, 2]);
        assert_eq!(doc_tight.paragraphs[1].lines, vec![3, 4, 5]);

        // 场景 2：双倍行距文档中的两段（字高 16px，段内行距 20px，段间距 42px，z=(42-20)/8=2.75 > 1.8）
        let double_spaced = vec![
            mk_line("First double-spaced paragraph line one", 40.0, 20.0, 420.0, 36.0),
            mk_line("continues cleanly on line two", 40.0, 56.0, 410.0, 72.0),
            mk_line("and finishes on line three.", 40.0, 92.0, 400.0, 108.0),
            mk_line("Second double-spaced paragraph starts here", 40.0, 150.0, 420.0, 166.0),
            mk_line("and merges with its second line", 40.0, 186.0, 410.0, 202.0),
            mk_line("as well as the closing line.", 40.0, 222.0, 390.0, 238.0),
        ];
        let doc_ds = reconstruct(double_spaced, vec![], "test".into(), 6, 500, 280);
        assert_eq!(doc_ds.paragraphs.len(), 2, "双倍行距两段应准确分为 2 段");
        assert_eq!(doc_ds.paragraphs[0].lines, vec![0, 1, 2]);
        assert_eq!(doc_ds.paragraphs[1].lines, vec![3, 4, 5]);
    }

    #[test]
    fn reconstruct_splits_h1_heading_from_tight_body_via_log_height_ratio() {
        // H1 标题（32px）紧贴 16px 正文（间距仅 6px），log_height_ratio(32, 16) = ln(2) ≈ 0.693 > 0.30，应断开。
        let lines = vec![
            mk_line("离线空间版面重建", 20.0, 20.0, 260.0, 52.0),
            mk_line("紧贴标题下方的正文第一行", 20.0, 58.0, 300.0, 74.0),
            mk_line("与第二行保持同字高并自动合并。", 20.0, 80.0, 290.0, 96.0),
        ];
        let doc = reconstruct(lines, vec![], "test".into(), 5, 360, 140);
        assert_eq!(doc.paragraphs.len(), 2, "32px H1 与 16px 紧贴正文应拆为 2 段");
        assert_eq!(doc.paragraphs[0].text, "离线空间版面重建");
        assert_eq!(
            doc.paragraphs[1].text,
            "紧贴标题下方的正文第一行与第二行保持同字高并自动合并。"
        );
    }

    #[test]
    fn reconstruct_keeps_narrow_sidebar_note_separate_from_body() {
        // 1) 主正文（左）+ 窄侧边栏注释（右），两者互不为最近邻且水平投影无重叠，不得合并
        let with_sidebar = vec![
            mk_line("主栏正文第一行讲述核心结构", 20.0, 20.0, 250.0, 36.0),
            mk_line("主栏正文第二行继续展开细节", 20.0, 42.0, 250.0, 58.0),
            mk_line("主栏正文第三行完成完整叙述。", 20.0, 64.0, 240.0, 80.0),
            mk_line("侧栏注记一", 310.0, 24.0, 390.0, 40.0),
            mk_line("侧栏注记二", 310.0, 46.0, 390.0, 62.0),
        ];
        let doc_side = reconstruct(with_sidebar, vec![], "test".into(), 5, 440, 120);
        assert_eq!(doc_side.paragraphs.len(), 2, "正文与右侧窄侧边栏应分为 2 段");
        assert!(doc_side.paragraphs[0].text.contains("主栏正文第一行"));
        assert!(!doc_side.paragraphs[0].text.contains("侧栏注记"));
        assert_eq!(doc_side.paragraphs[1].text, "侧栏注记一侧栏注记二");

        // 2) 单个左侧边注落在正文左缘之外且纵距很小（原本易触发首行缩进回退），因无水平重叠且非互为最近邻不得合并
        let margin_note = vec![
            mk_line("缩进主栏首行正文内容很长", 100.0, 20.0, 360.0, 36.0),
            mk_line("边注", 56.0, 42.0, 92.0, 58.0),
            mk_line("紧随其后的第二段正文行", 100.0, 64.0, 360.0, 80.0),
        ];
        let doc_margin = reconstruct(margin_note, vec![], "test".into(), 5, 420, 120);
        assert_eq!(doc_margin.paragraphs.len(), 3, "孤立边注不得与不重叠的正文行误合并");
        assert_eq!(doc_margin.paragraphs[1].text, "边注");
    }

    #[test]
    fn reconstruct_two_line_snippet_falls_back_to_height_threshold() {
        // 仅 2 行（仅 1 个行距样本 < 3）：字高 16px、间距 24px，不得受默认 32.0 干扰而误合并
        let lines = vec![
            mk_line("第一段短句", 20.0, 20.0, 160.0, 36.0),
            mk_line("第二段短句", 20.0, 60.0, 160.0, 76.0),
        ];
        let doc = reconstruct(lines, vec![], "test".into(), 4, 240, 120);
        assert_eq!(doc.paragraphs.len(), 2, "2 行大间距截图应回退行高阈值正确分段");
    }
}
