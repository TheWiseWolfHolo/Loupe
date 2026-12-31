// SPDX-License-Identifier: GPL-3.0-only
//! 剪贴板非图像内容贴图渲染（Claude Editorial 卡片）：
//! - 色值字面量（`#RGB` / `#RRGGBB` / `rgb(r, g, b)`）→ 248×148 色卡（大图色块 + Hex / RGB / HSL 等宽读数）；
//! - 普通文本 → 文本卡（120~560px 自适应宽、CJK/英文混排自动折行、最多 24 行溢出省略；代码用等宽字体）。
//!   文本卡保留排版结果，贴图缩放时重新排字。

use tiny_skia::{Pixmap, Transform};

use crate::editor::Point as FPoint;
use crate::ocr::{CharBox, OcrDocument, OcrLine, OcrParagraph};
use crate::render::text::{self as dwrite, FontSpec};
use crate::theme::Palette;

const COLOR_CARD_W: u32 = 248;
const COLOR_CARD_H: u32 = 148;
const COLOR_SWATCH_H: u32 = 82;

const TEXT_MIN_W: i32 = 120;
const TEXT_MAX_W: i32 = 560;
const TEXT_MAX_LINES: usize = 24;
const TEXT_PAD_X: i32 = 20;
const TEXT_PAD_Y: i32 = 15;
/// 行高（1 倍排版）。
const TEXT_LINE_H: f32 = 24.0;
/// 截断卡片底部提示条高度（1 倍排版，含分隔留白）。
const TEXT_FOOTER_H: f32 = 28.0;

/// 判断字符是否属于不可见空白、控制符或零宽格式字符。
pub(crate) fn is_invisible_char(ch: char) -> bool {
    ch.is_whitespace()
        || ch.is_control()
        || matches!(
            ch,
            '\u{00AD}'
                | '\u{034F}'
                | '\u{061C}'
                | '\u{115F}'
                | '\u{1160}'
                | '\u{17B4}'
                | '\u{17B5}'
                | '\u{180E}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{3164}'
                | '\u{FEFF}'
                | '\u{FFA0}'
        )
}

/// 文本是否包含至少一个可见字符（过滤纯空白、纯控制字符与纯零宽字符）。
pub(crate) fn has_visible_text(text: &str) -> bool {
    text.chars().any(|ch| !is_invisible_char(ch))
}

/// 解析常见色值字面量：`#RGB`、`#RRGGBB`、`rgb(r, g, b)`（忽略首尾空白与大小写）。
pub(super) fn parse_color_literal(s: &str) -> Option<[u8; 3]> {
    let s = s.trim();
    if let Some(hex) = s.strip_prefix('#') {
        if !hex.is_ascii() {
            return None;
        }
        return match hex.len() {
            3 => {
                let r = u8::from_str_radix(&hex[0..1], 16).ok()?;
                let g = u8::from_str_radix(&hex[1..2], 16).ok()?;
                let b = u8::from_str_radix(&hex[2..3], 16).ok()?;
                Some([r * 17, g * 17, b * 17])
            }
            6 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                Some([r, g, b])
            }
            _ => None,
        };
    }

    if s.as_bytes().get(..4).is_some_and(|p| p.eq_ignore_ascii_case(b"rgb(")) && s.ends_with(')') {
        let inner = &s[4..s.len() - 1];
        let mut parts = inner.split(',');
        let r = parts.next()?.trim().parse::<u8>().ok()?;
        let g = parts.next()?.trim().parse::<u8>().ok()?;
        let b = parts.next()?.trim().parse::<u8>().ok()?;
        if parts.next().is_some() {
            return None;
        }
        return Some([r, g, b]);
    }
    None
}

/// RGB `[0..=255]` → HSL `(h: 0..360, s: 0..=100, l: 0..=100)`。
fn rgb_to_hsl([r, g, b]: [u8; 3]) -> (u16, u8, u8) {
    let rf = r as f32 / 255.0;
    let gf = g as f32 / 255.0;
    let bf = b as f32 / 255.0;
    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let d = max - min;
    let l = (max + min) * 0.5;
    if d <= f32::EPSILON {
        return (0, 0, (l * 100.0).round() as u8);
    }
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let h_raw = if (max - rf).abs() <= f32::EPSILON {
        (gf - bf) / d + if gf < bf { 6.0 } else { 0.0 }
    } else if (max - gf).abs() <= f32::EPSILON {
        (bf - rf) / d + 2.0
    } else {
        (rf - gf) / d + 4.0
    };
    let h = (h_raw * 60.0).rem_euclid(360.0).round() as u16 % 360;
    (
        h,
        (s * 100.0).round().clamp(0.0, 100.0) as u8,
        (l * 100.0).round().clamp(0.0, 100.0) as u8,
    )
}

/// 填充矩形区域（纯不透明像素，straight 与 premultiplied 等价）。
fn fill_rect(pm: &mut Pixmap, x0: u32, y0: u32, x1: u32, y1: u32, rgba: [u8; 4]) {
    let w = pm.width() as usize;
    let x1 = x1.min(pm.width()) as usize;
    let y1 = y1.min(pm.height()) as usize;
    let data = pm.data_mut();
    for y in (y0 as usize)..y1 {
        let row = y * w;
        for x in (x0 as usize)..x1 {
            let o = (row + x) * 4;
            data[o..o + 4].copy_from_slice(&rgba);
        }
    }
}

/// 渲染 `248×148` Claude Editorial 色卡（返回不透明 straight RGBA 像素图）。
pub(super) fn render_color_card(rgb: [u8; 3], palette: &Palette) -> Option<Pixmap> {
    let mut pm = Pixmap::new(COLOR_CARD_W, COLOR_CARD_H)?;
    let bg = [palette.bg[0], palette.bg[1], palette.bg[2], 255];
    fill_rect(&mut pm, 0, 0, COLOR_CARD_W, COLOR_CARD_H, bg);
    fill_rect(
        &mut pm,
        0,
        0,
        COLOR_CARD_W,
        COLOR_SWATCH_H,
        [rgb[0], rgb[1], rgb[2], 255],
    );
    fill_rect(
        &mut pm,
        0,
        COLOR_SWATCH_H,
        COLOR_CARD_W,
        COLOR_SWATCH_H + 1,
        [palette.divider[0], palette.divider[1], palette.divider[2], 255],
    );

    let hex_str = format!("#{:02X}{:02X}{:02X}", rgb[0], rgb[1], rgb[2]);
    let rgb_str = format!("rgb({}, {}, {})", rgb[0], rgb[1], rgb[2]);
    let (h, s, l) = rgb_to_hsl(rgb);
    let hsl_str = format!("hsl({h}°, {s}%, {l}%)");

    let hex_spec = FontSpec::mono_medium(15.0);
    let sub_spec = FontSpec::mono(11.5);
    let tr = Transform::identity();
    dwrite::draw(&mut pm, FPoint::new(14.0, 90.0), &hex_str, &hex_spec, palette.text, tr);
    dwrite::draw(
        &mut pm,
        FPoint::new(14.0, 112.0),
        &rgb_str,
        &sub_spec,
        palette.text_dim,
        tr,
    );
    dwrite::draw(
        &mut pm,
        FPoint::new(14.0, 128.0),
        &hsl_str,
        &sub_spec,
        palette.text_dim,
        tr,
    );
    Some(pm)
}

/// 文本贴图的排版结果。保留折好的可见预览行与完整未截断原文：
/// 贴图缩放时按新字号重新排字保持清晰，复制全文时永不丢失超过 24 行的内容。
pub(super) struct TextCard {
    /// 完整未截断原文（仅统一去掉 `\r`，`Ctrl+C` / `Shift+C` / 右键复制全文直接取这里）。
    full_text: String,
    /// 可见预览行（最多 24 行，超长时末行以 `…` 收尾）。
    lines: Vec<String>,
    /// 与 `lines` 一一对应的未加省略号原文，供 `document()` 完整重建选字文本。
    raw_lines: Vec<String>,
    /// 每一行是不是上一行折下来的。
    wrapped: Vec<bool>,
    /// 超出 24 行的剩余行 `(行文本, 是否接续上一段)`，用于 `OcrDocument` 全文复制零丢失。
    overflow_lines: Vec<(String, bool)>,
    /// 被折叠隐藏的剩余行数（未截断时为 0）。
    hidden_lines: usize,
    /// 截断卡片底部提示文案（如 `… 还有 26 行（Ctrl+C 复制全文）`）。
    footer: Option<String>,
    mono: bool,
    /// 1 倍排版下最宽一行的宽度（含底部提示条）。
    widest: f32,
    palette: &'static Palette,
}

impl TextCard {
    /// 纯空白、纯控制字符或仅含零宽不可见字符的文本返回 `None`，避免贴出空卡片。
    pub(super) fn new(text: &str, palette: &'static Palette) -> Option<Self> {
        if !has_visible_text(text) {
            return None;
        }
        let full_text = text.replace('\r', "");
        let mono = looks_like_code(&full_text);
        let spec = text_font(mono, 1.0);
        let max_text_w = (TEXT_MAX_W - TEXT_PAD_X * 2) as f32;
        let wrapped_res = wrap_lines(&full_text, &spec, max_text_w, TEXT_MAX_LINES);
        if wrapped_res.lines.is_empty() {
            return None;
        }
        let mut widest = wrapped_res
            .lines
            .iter()
            .map(|l| dwrite::measure(l, &spec).0)
            .fold(0.0f32, f32::max);
        if widest <= 0.5 {
            return None;
        }
        let footer = (wrapped_res.hidden_lines > 0)
            .then(|| format!("… 还有 {} 行（Ctrl+C 复制全文）", wrapped_res.hidden_lines));
        if let Some(ref f) = footer {
            let footer_spec = footer_font(1.0);
            widest = widest.max(dwrite::measure(f, &footer_spec).0.min(max_text_w));
        }
        Some(Self {
            full_text,
            lines: wrapped_res.lines,
            raw_lines: wrapped_res.raw_lines,
            wrapped: wrapped_res.wrapped,
            overflow_lines: wrapped_res.overflow_lines,
            hidden_lines: wrapped_res.hidden_lines,
            footer,
            mono,
            widest,
            palette,
        })
    }

    /// 完整未截断原文（`Ctrl+C` / `Shift+C` / 右键「复制全文」直接返回）。
    pub(super) fn full_text(&self) -> &str {
        &self.full_text
    }

    /// 预览卡片折叠隐藏的剩余行数（未截断时为 0）。
    #[allow(dead_code)]
    pub(super) fn hidden_lines(&self) -> usize {
        self.hidden_lines
    }

    /// 截断卡片的底部提示文案。
    #[allow(dead_code)]
    pub(super) fn footer(&self) -> Option<&str> {
        self.footer.as_deref()
    }

    /// 缩放系数 `k` 下的卡片尺寸。
    pub(super) fn size(&self, k: f32) -> (u32, u32) {
        let w = (TEXT_PAD_X * 2) as f32 + self.widest.ceil() + 1.0;
        let w = w.clamp(TEXT_MIN_W as f32, TEXT_MAX_W as f32);
        let footer_h = if self.footer.is_some() { TEXT_FOOTER_H } else { 0.0 };
        let h = (TEXT_PAD_Y * 2) as f32 + self.lines.len() as f32 * TEXT_LINE_H + footer_h;
        ((w * k).round().max(1.0) as u32, (h * k).round().max(1.0) as u32)
    }

    /// 按缩放系数 `k` 渲染整张卡片。
    pub(super) fn render(&self, k: f32) -> Option<Pixmap> {
        let (w, h) = self.size(k);
        self.render_into(k, w, h)
    }

    /// 按缩放系数 `k` 排字，画进指定尺寸的画布（底色铺满）。
    pub(super) fn render_into(&self, k: f32, w: u32, h: u32) -> Option<Pixmap> {
        let p = self.palette;
        let mut pm = Pixmap::new(w, h)?;
        fill_rect(&mut pm, 0, 0, w, h, [p.bg[0], p.bg[1], p.bg[2], 255]);
        let spec = text_font(self.mono, k);
        let (_, glyph_h) = dwrite::measure("测Ag", &spec);
        let line_h = TEXT_LINE_H * k;
        let x = TEXT_PAD_X as f32 * k;
        for (i, line) in self.lines.iter().enumerate() {
            if line.is_empty() {
                continue;
            }
            let y = TEXT_PAD_Y as f32 * k + i as f32 * line_h + (line_h - glyph_h) / 2.0;
            dwrite::draw(&mut pm, FPoint::new(x, y), line, &spec, p.text, Transform::identity());
        }
        if let Some(ref footer) = self.footer {
            let div_y = (TEXT_PAD_Y as f32 * k + self.lines.len() as f32 * line_h + 5.0 * k).round() as u32;
            let pad_x = (TEXT_PAD_X as f32 * k).round() as u32;
            if div_y < h && pad_x * 2 < w {
                fill_rect(
                    &mut pm,
                    pad_x,
                    div_y,
                    w - pad_x,
                    (div_y + (1.0 * k).round().max(1.0) as u32).min(h),
                    [p.divider[0], p.divider[1], p.divider[2], 255],
                );
            }
            let fspec = footer_font(k);
            let (_, fh) = dwrite::measure("测Ag", &fspec);
            let fy = TEXT_PAD_Y as f32 * k
                + self.lines.len() as f32 * line_h
                + 6.0 * k
                + ((TEXT_FOOTER_H - 6.0) * k - fh) / 2.0;
            dwrite::draw(
                &mut pm,
                FPoint::new(x, fy),
                footer,
                &fspec,
                p.text_dim,
                Transform::identity(),
            );
        }
        Some(pm)
    }

    /// 按缩放系数 `k` 排出每个字的位置，供贴图上直接拖选文字。
    /// 可见行位置来自排版本身；超 24 行的截断文本以零面积溢出记录附于末尾，
    /// 保证 `Ctrl+A` / 浮动条「复制」同样得到 100% 未截断全文。
    pub(super) fn document(&self, k: f32, w: u32, h: u32) -> OcrDocument {
        let spec = text_font(self.mono, k);
        let line_h = TEXT_LINE_H * k;
        let x0 = TEXT_PAD_X as f32 * k;
        let max_x = w as f32;
        let mut lines: Vec<OcrLine> = Vec::new();
        let mut paragraphs: Vec<OcrParagraph> = Vec::new();
        for (i, text) in self.raw_lines.iter().enumerate() {
            if text.is_empty() {
                continue;
            }
            let top = TEXT_PAD_Y as f32 * k + i as f32 * line_h;
            let bottom = top + line_h;
            let mut chars = Vec::with_capacity(text.len());
            let mut left = x0;
            for (start, ch) in text.char_indices() {
                let end = start + ch.len_utf8();
                let right = (x0 + dwrite::measure(&text[..end], &spec).0).min(max_x);
                let l = left.min(right);
                chars.push(CharBox {
                    byte_start: start,
                    byte_end: end,
                    rect: [l, top, right, bottom],
                });
                left = right;
            }
            let bbox = [x0, top, left, bottom];
            let joins = self.wrapped[i] && !paragraphs.is_empty();
            if joins && let Some(para) = paragraphs.last_mut() {
                para.lines.push(lines.len());
                para.text.push_str(text);
                para.bbox = [para.bbox[0], para.bbox[1], para.bbox[2].max(left), bottom];
            } else {
                paragraphs.push(OcrParagraph {
                    lines: vec![lines.len()],
                    text: text.clone(),
                    bbox,
                });
            }
            lines.push(OcrLine {
                text: text.clone(),
                quad: [[x0, top], [left, top], [left, bottom], [x0, bottom]],
                bbox,
                chars,
                score: 1.0,
                same_row_as_prev: false,
                row_gap_px: 0.0,
                paragraph: paragraphs.len() - 1,
            });
        }
        // 超 24 行溢出部分以零面积锚点附于文档尾部：不干扰可见区鼠标命中，但全文复制一字不丢
        let anchor_y = (h as f32).max(TEXT_PAD_Y as f32 * k);
        let zero_box = [x0, anchor_y, x0, anchor_y];
        for (text, joins_prev) in &self.overflow_lines {
            if text.is_empty() {
                continue;
            }
            let chars: Vec<CharBox> = text
                .char_indices()
                .map(|(start, ch)| CharBox {
                    byte_start: start,
                    byte_end: start + ch.len_utf8(),
                    rect: zero_box,
                })
                .collect();
            if *joins_prev && let Some(para) = paragraphs.last_mut() {
                para.lines.push(lines.len());
                para.text.push_str(text);
            } else {
                paragraphs.push(OcrParagraph {
                    lines: vec![lines.len()],
                    text: text.clone(),
                    bbox: zero_box,
                });
            }
            lines.push(OcrLine {
                text: text.clone(),
                quad: [[x0, anchor_y], [x0, anchor_y], [x0, anchor_y], [x0, anchor_y]],
                bbox: zero_box,
                chars,
                score: 1.0,
                same_row_as_prev: false,
                row_gap_px: 0.0,
                paragraph: paragraphs.len() - 1,
            });
        }
        OcrDocument {
            lines,
            paragraphs,
            qrs: Vec::new(),
            barcodes: Vec::new(),
            engine: "text".into(),
            elapsed_ms: 0,
            img_w: w,
            img_h: h,
        }
    }

    /// 把按 `k` 重新排好的卡片盖到已缩放的贴图帧上；`off` 是边框扩展缩放后的宽度。
    pub(super) fn paint_over(&self, frame: &mut Pixmap, off: u32, k: f32) {
        let (fw, fh) = (frame.width(), frame.height());
        if fw <= off * 2 || fh <= off * 2 {
            return;
        }
        let (w, h) = (fw - off * 2, fh - off * 2);
        let Some(card) = self.render_into(k, w, h) else {
            return;
        };
        let row = w as usize * 4;
        for y in 0..h as usize {
            let dst = ((y + off as usize) * fw as usize + off as usize) * 4;
            frame.data_mut()[dst..dst + row].copy_from_slice(&card.data()[y * row..(y + 1) * row]);
        }
    }
}

/// 文本卡的字体：代码用等宽，其余用界面字体。
fn text_font(mono: bool, k: f32) -> FontSpec {
    if mono {
        FontSpec::mono(13.5 * k)
    } else {
        FontSpec::ui(15.0 * k)
    }
}

/// 截断卡片底部提示条字体。
fn footer_font(k: f32) -> FontSpec {
    FontSpec::ui(12.0 * k)
}

/// 多行文本里过半的行带缩进，或以 `{ } ; )` 结尾，就当作代码。
fn looks_like_code(text: &str) -> bool {
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    if lines.len() < 2 {
        return false;
    }
    let code = lines
        .iter()
        .filter(|l| l.starts_with("  ") || l.starts_with('\t') || l.trim_end().ends_with(['{', '}', ';', ')']))
        .count();
    code * 2 > lines.len()
}

struct WrappedCard {
    lines: Vec<String>,
    raw_lines: Vec<String>,
    wrapped: Vec<bool>,
    overflow_lines: Vec<(String, bool)>,
    hidden_lines: usize,
}

/// 将文本按视觉宽度折行（优先英文词边界、支持 CJK 任意字边界），超 `max_lines` 时末行加 `…`，
/// 同时完整记录剩余溢出内容与隐藏行数，不截断底层的全文数据。
fn wrap_lines(raw: &str, spec: &FontSpec, max_w: f32, max_lines: usize) -> WrappedCard {
    let trimmed = raw.trim_end_matches('\n');
    let mut out = Vec::new();
    let mut raw_lines = Vec::new();
    let mut wrapped = Vec::new();
    let mut overflow_lines = Vec::new();
    let mut hidden_lines = 0usize;
    let mut truncated = false;

    let mut paras = trimmed.split('\n');
    while let Some(para_raw) = paras.next() {
        if out.len() >= max_lines {
            truncated = true;
            overflow_lines.push((para_raw.to_string(), false));
            hidden_lines += 1;
            for rem in paras {
                overflow_lines.push((rem.to_string(), false));
                hidden_lines += 1;
            }
            break;
        }
        if para_raw.is_empty() {
            out.push(String::new());
            raw_lines.push(String::new());
            wrapped.push(false);
            continue;
        }
        let para_expanded = para_raw.replace('\t', "    ");
        let mut rest = para_expanded.as_str();
        let mut first = true;
        while !rest.is_empty() {
            if out.len() >= max_lines {
                truncated = true;
                let avg_chars = out
                    .iter()
                    .filter(|l| !l.is_empty())
                    .map(|l| l.chars().count())
                    .max()
                    .unwrap_or(24)
                    .max(1);
                let tail_est = rest.chars().count().div_ceil(avg_chars).max(1);
                hidden_lines += tail_est;
                overflow_lines.push((rest.to_string(), !first));
                for rem in paras.by_ref() {
                    overflow_lines.push((rem.to_string(), false));
                    hidden_lines += 1;
                }
                break;
            }
            wrapped.push(!first);
            first = false;
            if dwrite::measure(rest, spec).0 <= max_w {
                out.push(rest.to_string());
                raw_lines.push(rest.to_string());
                break;
            }
            let split_at = find_wrap_split(rest, spec, max_w);
            let piece = rest[..split_at].trim_end();
            let line_str = if piece.is_empty() {
                rest[..split_at].to_string()
            } else {
                piece.to_string()
            };
            out.push(line_str.clone());
            raw_lines.push(line_str);
            rest = rest[split_at..].trim_start_matches(' ');
        }
        if truncated {
            break;
        }
    }

    if truncated && let Some(last) = out.last_mut() {
        append_ellipsis(last, spec, max_w);
    }
    WrappedCard {
        lines: out,
        raw_lines,
        wrapped,
        overflow_lines,
        hidden_lines,
    }
}

/// 在有效 UTF-8 字符边界上二分查找最大可容纳前缀，必要时回退到前一个空格避免截断英文单词。
fn find_wrap_split(s: &str, spec: &FontSpec, max_w: f32) -> usize {
    let mut bounds: Vec<usize> = s.char_indices().map(|(i, _)| i).collect();
    bounds.push(s.len());
    let char_count = bounds.len() - 1;
    if char_count <= 1 {
        return s.len();
    }

    let (mut lo, mut hi) = (1usize, char_count);
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if dwrite::measure(&s[..bounds[mid]], spec).0 <= max_w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let mut idx = lo.max(1);

    // 若切点落在连续 ASCII 词中间，尝试回退到后半段内的最后一个空格
    if idx < char_count {
        let prev_ch = s[..bounds[idx]].chars().next_back();
        let next_ch = s[bounds[idx]..].chars().next();
        if prev_ch.is_some_and(|c| c.is_ascii_alphanumeric()) && next_ch.is_some_and(|c| c.is_ascii_alphanumeric()) {
            let min_keep = idx / 3;
            if let Some(sp) = (min_keep..idx).rev().find(|&k| s[bounds[k]..].starts_with(' ')) {
                idx = sp + 1;
            }
        }
    }
    bounds[idx]
}

fn append_ellipsis(line: &mut String, spec: &FontSpec, max_w: f32) {
    let trimmed = line.trim_end().to_string();
    *line = trimmed;
    loop {
        let candidate = format!("{line}…");
        if line.is_empty() || dwrite::measure(&candidate, spec).0 <= max_w {
            *line = candidate;
            return;
        }
        line.pop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{DARK, LIGHT};

    #[test]
    fn parse_color_literal_accepts_hex3_hex6_and_rgb() {
        assert_eq!(parse_color_literal("#fff"), Some([255, 255, 255]));
        assert_eq!(parse_color_literal("  #0aF \n"), Some([0, 170, 255]));
        assert_eq!(parse_color_literal("#D97757"), Some([217, 119, 87]));
        assert_eq!(parse_color_literal("#262624"), Some([38, 38, 36]));
        assert_eq!(parse_color_literal("rgb(217, 119, 87)"), Some([217, 119, 87]));
        assert_eq!(parse_color_literal("RGB( 0 , 128 , 255 )"), Some([0, 128, 255]));
    }

    #[test]
    fn parse_color_literal_rejects_invalid_inputs() {
        for bad in [
            "",
            "#12",
            "#1234",
            "#1234567",
            "#gggggg",
            "rgb(256, 0, 0)",
            "rgb(1, 2)",
            "rgb(1, 2, 3, 4)",
            "color #D97757",
            "rgba(1, 2, 3, 0.5)",
            "#你",
            "#你好",
            "你好世界测试文本",
        ] {
            assert_eq!(parse_color_literal(bad), None, "不应误判为色值：{bad:?}");
        }
    }

    #[test]
    fn rgb_to_hsl_matches_reference_values() {
        assert_eq!(rgb_to_hsl([255, 0, 0]), (0, 100, 50));
        assert_eq!(rgb_to_hsl([0, 255, 0]), (120, 100, 50));
        assert_eq!(rgb_to_hsl([0, 0, 255]), (240, 100, 50));
        assert_eq!(rgb_to_hsl([128, 128, 128]), (0, 0, 50));
        let (h, s, l) = rgb_to_hsl([217, 119, 87]);
        assert!((14..=16).contains(&h) && (62..=64).contains(&s) && (59..=61).contains(&l));
    }

    #[test]
    fn color_card_has_expected_size_swatch_and_ink() {
        let pm = render_color_card([217, 119, 87], &LIGHT).unwrap();
        assert_eq!((pm.width(), pm.height()), (COLOR_CARD_W, COLOR_CARD_H));
        // 上部色块区像素为目标色
        let top = (20 * COLOR_CARD_W as usize + 40) * 4;
        assert_eq!(&pm.data()[top..top + 4], &[217, 119, 87, 255]);
        // 全图不透明（供 straight→premul 管线无损入库）
        assert!(pm.data().as_chunks::<4>().0.iter().all(|px| px[3] == 255));
        // 下部信息区存在文字着墨（非纯背景色）
        let footer_ink = pm.data()[(COLOR_SWATCH_H as usize + 2) * COLOR_CARD_W as usize * 4..]
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[0] != LIGHT.bg[0] || px[1] != LIGHT.bg[1] || px[2] != LIGHT.bg[2])
            .count();
        assert!(footer_ink > 40, "色卡底部应有等宽色值读数：{footer_ink}");
    }

    #[test]
    fn text_card_wraps_clamps_width_and_truncates_at_24_lines() {
        assert!(TextCard::new("   \r\n\t ", &DARK).is_none());

        let short = TextCard::new("你好 Loupe", &LIGHT).unwrap().render(1.0).unwrap();
        assert!(short.width() >= TEXT_MIN_W as u32 && short.width() <= TEXT_MAX_W as u32);
        assert_eq!(&short.data()[0..4], &[LIGHT.bg[0], LIGHT.bg[1], LIGHT.bg[2], 255]);
        assert!(short.data().as_chunks::<4>().0.iter().all(|px| px[3] == 255));

        let many_lines = (1..=40)
            .map(|i| format!("第 {i} 行：中英文 mixed 便签内容测试"))
            .collect::<Vec<_>>()
            .join("\n");
        let card = TextCard::new(&many_lines, &DARK).unwrap();
        assert_eq!(card.lines.len(), TEXT_MAX_LINES);
        assert!(card.lines.last().unwrap().ends_with('…'), "超 24 行应以省略号收尾");
        let long_card = card.render(1.0).unwrap();
        assert!(long_card.width() <= TEXT_MAX_W as u32);
        assert!(long_card.height() > short.height());
    }

    /// 放大 3 倍是重新排字：尺寸按比例变大，笔画像素远多于 1 倍。
    #[test]
    fn text_card_rerenders_at_scale() {
        let card = TextCard::new("清晰的字 sharp text", &LIGHT).unwrap();
        let (w1, h1) = card.size(1.0);
        let (w3, h3) = card.size(3.0);
        assert!(w3.abs_diff(w1 * 3) <= 2 && h3.abs_diff(h1 * 3) <= 2);
        let ink = |pm: &Pixmap| pm.data().as_chunks::<4>().0.iter().filter(|px| px[0] < 128).count();
        let (small, big) = (card.render(1.0).unwrap(), card.render(3.0).unwrap());
        assert!(ink(&big) > ink(&small) * 6, "3 倍应有约 9 倍的笔画像素");

        let mut frame = Pixmap::new(w3 + 16, h3 + 16).unwrap();
        card.paint_over(&mut frame, 8, 3.0);
        assert_eq!(frame.data()[3], 0, "边框扩展区不应被覆盖");
        let inside = (8 * (w3 as usize + 16) + 8) * 4;
        assert_eq!(frame.data()[inside + 3], 255);
    }

    #[test]
    fn code_like_text_uses_mono() {
        assert!(looks_like_code("fn main() {\n    run();\n}"));
        assert!(!looks_like_code("今天天气不错\n适合出去走走"));
        assert!(!looks_like_code("single line;"));
    }

    /// 导出文本卡渲染图到 `%TEMP%\loupe-visual-qa`（含边框和阴影，1 倍与 3 倍）。
    #[test]
    #[ignore]
    fn text_card_visual_dump() {
        let dir = std::env::temp_dir().join("loupe-visual-qa");
        std::fs::create_dir_all(&dir).unwrap();
        let prose = "贴图放大以后文字应该是清晰的。
Loupe re-renders text pins at the new size, so glyph edges stay sharp at any zoom.";
        let code = "fn main() {
    let shot = capture(Region::Active);
    pin(shot);
}";
        for (theme, palette) in [("light", &LIGHT), ("dark", &DARK)] {
            for (name, text) in [("prose", prose), ("code", code)] {
                let card = TextCard::new(text, palette).unwrap();
                for k in [1.25f32, 3.75] {
                    let framed = crate::pin::border::with_border(&card.render(k).unwrap(), true).unwrap();
                    let straight = crate::pin::scale::unpremultiply_pixmap(&framed).unwrap();
                    straight
                        .save_png(dir.join(format!("text-card-{name}-{theme}-{k}.png")))
                        .unwrap();
                }
            }
        }
    }

    /// 可选文字来自排版：每个字一个框，全文一字不差。
    #[test]
    fn text_card_document_has_exact_chars() {
        let text = "第一行 hello\n第二行";
        let card = TextCard::new(text, &LIGHT).unwrap();
        let (w, h) = card.size(2.0);
        let doc = card.document(2.0, w, h);
        assert_eq!(doc.lines.len(), 2);
        assert_eq!(doc.lines[0].chars.len(), "第一行 hello".chars().count());
        for line in &doc.lines {
            let mut prev = line.bbox[0];
            for c in &line.chars {
                assert!(
                    c.rect[0] >= prev - 0.01 && c.rect[2] >= c.rect[0],
                    "字符框应从左到右排开"
                );
                assert!(c.rect[2] <= w as f32 && c.rect[3] <= h as f32);
                prev = c.rect[2];
            }
        }
        assert!(doc.lines[1].bbox[1] >= doc.lines[0].bbox[3] - 0.01);
        assert_eq!(crate::ocr::layout::extract_text(&doc, None, true), text);
    }

    /// 折行出来的几行属于同一段，复制时接回一行。
    #[test]
    fn wrapped_lines_copy_back_as_one_paragraph() {
        let long = "折行".repeat(60);
        let card = TextCard::new(&long, &LIGHT).unwrap();
        assert!(card.lines.len() > 1 && card.wrapped[1]);
        let (w, h) = card.size(1.0);
        let doc = card.document(1.0, w, h);
        assert_eq!(doc.paragraphs.len(), 1);
        assert_eq!(crate::ocr::layout::extract_text(&doc, None, true), long);
    }

    #[test]
    fn invisible_and_zero_width_text_is_rejected() {
        for blank in [
            "",
            "   \t\r\n ",
            "\u{200B}\u{200C}\u{FEFF}",
            "\x00\x07\x1B",
            "\u{200E}\u{2060}",
        ] {
            assert!(!has_visible_text(blank), "不可见文本应判为空：{blank:?}");
            assert!(
                TextCard::new(blank, &LIGHT).is_none(),
                "不可见文本不应生成卡片：{blank:?}"
            );
        }
        assert!(has_visible_text("\u{FEFF}Loupe"));
        assert!(TextCard::new("\u{FEFF}Loupe", &LIGHT).is_some());
    }

    /// 长云端 OCR 结果（55 行 / 超 3000 字）预览封顶 24 行并带底部提示，同时完整保留全部正文。
    #[test]
    fn long_cloud_ocr_text_card_preserves_full_untruncated_text() {
        let many_lines = (1..=55)
            .map(|i| format!("Line {i:02}: Cloud OCR long paragraph content 识别内容校验"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(many_lines.chars().count() > 2400);

        let card = TextCard::new(&many_lines, &LIGHT).unwrap();
        assert_eq!(card.lines.len(), TEXT_MAX_LINES);
        assert_eq!(card.hidden_lines(), 55 - TEXT_MAX_LINES);
        assert_eq!(card.footer(), Some("… 还有 31 行（Ctrl+C 复制全文）"));
        assert_eq!(card.full_text(), many_lines, "TextCard 必须保留 100% 未截断全文");

        let (w, h) = card.size(1.0);
        let doc = card.document(1.0, w, h);
        let extracted = crate::ocr::layout::extract_text(&doc, None, true);
        assert_eq!(
            extracted, many_lines,
            "OcrDocument 导出全文同样不得丢失 25 行之后的内容"
        );
        assert!(card.render(1.0).is_some());
    }
}
